//! ELF32 `PT_LOAD` segment merger powered by the `object` crate.
//!
//! Combines `kernel.elf` and `userspace.elf` into a single ARM ELF32 executable
//! with non-overlapping loadable segments and `e_entry = kernel.e_entry`.

use std::path::Path;

use object::Endianness;
use object::elf::{self, FileHeader32};
use object::read::elf::{ElfFile32, FileHeader, ProgramHeader};
use object::write::elf as welf;

#[derive(Debug, Clone)]
pub struct LoadSegment {
    pub p_vaddr: u32,
    pub p_paddr: u32,
    pub p_memsz: u32,
    pub p_flags: u32,
    pub p_align: u32,
    pub data: Vec<u8>,
}

fn parse_elf32(path: &Path) -> Result<(u32, u32, Vec<LoadSegment>), String> {
    let bytes = std::fs::read(path)
        .map_err(|e| format!("failed to read ELF {}: {e}", path.display()))?;
    let elf_file = ElfFile32::<Endianness>::parse(&*bytes)
        .map_err(|e| format!("failed to parse ELF32 {}: {e}", path.display()))?;
    let endian = elf_file.endian();
    let hdr: &FileHeader32<Endianness> = elf_file.elf_header();
    let e_entry = hdr.e_entry(endian);
    let e_flags = hdr.e_flags(endian);

    let mut segs = Vec::new();
    for ph in elf_file.elf_program_headers() {
        if ph.p_type(endian) != elf::PT_LOAD {
            continue;
        }
        let data = ph
            .data(endian, &*bytes)
            .map_err(|_| format!("truncated PT_LOAD segment in {}", path.display()))?;
        let p_memsz = ph.p_memsz(endian);
        if data.is_empty() && p_memsz == 0 {
            continue;
        }
        segs.push(LoadSegment {
            p_vaddr: ph.p_vaddr(endian),
            p_paddr: ph.p_paddr(endian),
            p_memsz,
            p_flags: ph.p_flags(endian),
            p_align: ph.p_align(endian).max(4),
            data: data.to_vec(),
        });
    }
    Ok((e_entry, e_flags, segs))
}

/// Returns the tightest `(min_paddr, max_end_paddr)` across all file-backed `PT_LOAD`
/// segments in an ELF (used to determine exact Flash footprint of `userspace.elf`).
pub fn elf_flash_bounds(path: &Path) -> Result<(u32, u32), String> {
    let (_entry, _flags, segs) = parse_elf32(path)?;
    let mut min_addr = u32::MAX;
    let mut max_end = 0u32;
    for s in &segs {
        if !s.data.is_empty() {
            min_addr = min_addr.min(s.p_paddr);
            max_end = max_end.max(s.p_paddr + s.data.len() as u32);
        }
    }
    if min_addr == u32::MAX {
        return Err(format!("no loadable data segments in {}", path.display()));
    }
    Ok((min_addr, max_end))
}

/// Returns `(flash_used, ram_used)` in bytes relative to `flash.base` and `ram.base`
/// across all `PT_LOAD` segments in an ELF (accounts for `.data` in both Flash LMA and RAM VMA).
pub fn elf_memory_used(
    path: &Path,
    flash_base: u32,
    flash_size: u32,
    ram_base: u32,
    ram_size: u32,
) -> Result<(u32, u32), String> {
    let (_entry, _flags, segs) = parse_elf32(path)?;
    let flash_end = flash_base.saturating_add(flash_size);
    let ram_end = ram_base.saturating_add(ram_size);

    let mut max_flash = flash_base;
    let mut max_ram = ram_base;
    for s in &segs {
        if !s.data.is_empty() && s.p_paddr >= flash_base && s.p_paddr < flash_end {
            max_flash = max_flash.max(s.p_paddr + s.data.len() as u32);
        }
        if s.p_memsz > 0 && s.p_vaddr >= ram_base && s.p_vaddr < ram_end {
            max_ram = max_ram.max(s.p_vaddr + s.p_memsz);
        }
    }
    Ok((max_flash - flash_base, max_ram - ram_base))
}

/// Merge `kernel.elf` and `userspace.elf` into a single ARM ELF32 executable.
pub fn merge_elfs(kernel_elf: &Path, userspace_elf: &Path, out_elf: &Path) -> Result<(), String> {
    let (k_entry, k_flags, k_segs) = parse_elf32(kernel_elf)?;
    let (_u_entry, _u_flags, u_segs) = parse_elf32(userspace_elf)?;

    let mut all_segs = Vec::with_capacity(k_segs.len() + u_segs.len());
    all_segs.extend(k_segs);
    // Keep only Flash/file-backed segments from userspace (task RAM is owned by Hubris tasks)
    for seg in u_segs {
        if !seg.data.is_empty() {
            all_segs.push(seg);
        }
    }

    // Verify no overlapping physical file-backed spans
    let mut spans: Vec<(u32, u32)> = all_segs
        .iter()
        .filter(|s| !s.data.is_empty())
        .map(|s| (s.p_paddr, s.p_paddr + s.data.len() as u32))
        .collect();
    spans.sort_unstable();
    for w in spans.windows(2) {
        if w[0].1 > w[1].0 {
            return Err(format!(
                "overlapping loadable segments: 0x{:08x}..0x{:08x} and 0x{:08x}..0x{:08x}",
                w[0].0, w[0].1, w[1].0, w[1].1
            ));
        }
    }

    let mut buf = Vec::new();
    let mut writer = welf::Writer::new(Endianness::Little, false, &mut buf);

    writer.reserve_file_header();
    writer.reserve_program_headers(all_segs.len() as u32);
    let mut seg_offsets = Vec::with_capacity(all_segs.len());
    for seg in &all_segs {
        let align = (seg.p_align as usize).clamp(4, 4096);
        let off = writer.reserve(seg.data.len(), align);
        seg_offsets.push(off as u64);
    }

    writer
        .write_file_header(&welf::FileHeader {
            os_abi: elf::ELFOSABI_NONE,
            abi_version: 0,
            e_type: elf::ET_EXEC,
            e_machine: elf::EM_ARM,
            e_entry: k_entry as u64,
            e_flags: k_flags,
        })
        .map_err(|e| format!("failed to write ELF header: {e}"))?;

    writer.write_align_program_headers();
    for (seg, &foff) in all_segs.iter().zip(&seg_offsets) {
        writer.write_program_header(&welf::ProgramHeader {
            p_type: elf::PT_LOAD,
            p_flags: seg.p_flags,
            p_offset: foff,
            p_vaddr: seg.p_vaddr as u64,
            p_paddr: seg.p_paddr as u64,
            p_filesz: seg.data.len() as u64,
            p_memsz: seg.p_memsz as u64,
            p_align: seg.p_align as u64,
        });
    }

    for seg in &all_segs {
        let align = (seg.p_align as usize).clamp(4, 4096);
        writer.write_align(align);
        writer.write(&seg.data);
    }

    if let Some(parent) = out_elf.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = std::fs::create_dir_all(parent);
        }
    }
    std::fs::write(out_elf, &buf)
        .map_err(|e| format!("failed to write merged ELF {}: {e}", out_elf.display()))
}
