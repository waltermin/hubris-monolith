//! Generates `HUBRIS_KCONFIG` (RON) and builds unmodified upstream
//! `oxidecomputer/hubris/sys/kern` wrapped in a minimal chip-startup crate.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::config::{ChipConfig, HubrisConfig, MemRange};
use crate::layout::PlannedLayout;

const HUBRIS_SPARSE_PATHS: &[&str] = &[
    "sys/kern",
    "sys/kerncore",
    "sys/abi",
    "sys/hostcall",
    "sys/userlib",
    "lib/phash",
    "lib/unwrap-lite",
    "lib/armv8-m-mpu",
    "lib/counters",
    "lib/toml-task",
    "build/kconfig",
    "build/util",
    "build/call_rustfmt",
    "build/phash-gen",
];

fn git_head_rev(repo_dir: &Path) -> Option<String> {
    let out = Command::new("git")
        .current_dir(repo_dir)
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_ascii_lowercase())
}

fn has_required_hubris_files(dir: &Path) -> bool {
    dir.join("sys/kern/Cargo.toml").exists()
        && dir.join("sys/hostcall/Cargo.toml").exists()
        && dir.join("lib/toml-task/Cargo.toml").exists()
        && dir.join("lib/armv8-m-mpu/Cargo.toml").exists()
}

/// Resolve a commit hash prefix (7..=40 hex chars) against all commits in `repo_dir`,
/// returning the unique 40-char commit SHA or bailing if missing or ambiguous.
fn resolve_unambiguous_commit(repo_dir: &Path, rev_prefix: &str) -> Result<String, String> {
    let out = Command::new("git")
        .current_dir(repo_dir)
        .args(["rev-list", "--all"])
        .output()
        .map_err(|e| format!("failed to run git rev-list: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git rev-list failed in {}: {}",
            repo_dir.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }

    let mut matches: Vec<String> = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let sha = line.trim().to_ascii_lowercase();
        if sha.starts_with(rev_prefix) {
            matches.push(sha);
        }
    }

    match matches.len() {
        0 => Err(format!(
            "pinned hubris rev `{rev_prefix}` not found in repository"
        )),
        1 => Ok(matches.pop().unwrap()),
        n => {
            let preview: Vec<&str> = matches.iter().take(5).map(|s| s.as_str()).collect();
            let suffix = if n > 5 { ", ..." } else { "" };
            Err(format!(
                "ambiguous short hubris_rev `{rev_prefix}` matches {n} commits ({}{suffix}); provide a longer commit hash prefix",
                preview.join(", ")
            ))
        }
    }
}

/// Ensure we have a local checkout of `oxidecomputer/hubris` at the pinned
/// commit hash (7..=40 hex chars) containing `sys/kern` and its workspace dependencies.
pub fn ensure_hubris_checkout(
    cfg: &HubrisConfig,
    cache_root: &Path,
    offline: bool,
) -> Result<PathBuf, String> {
    if let Some(ref local) = cfg.kernel.hubris_path {
        if local.join("sys/kern/Cargo.toml").exists() {
            return Ok(local.clone());
        }
        return Err(format!(
            "[kernel].hubris_path `{}` does not contain `sys/kern/Cargo.toml`",
            local.display()
        ));
    }

    let rev = cfg.kernel.hubris_rev.as_deref().ok_or_else(|| {
        "missing required `[kernel].hubris_rev` (must be a pinned 7-40 char hex git commit hash)"
            .to_string()
    })?;
    let rev = crate::config::validate_git_rev(rev)?;

    let checkout_dir = cache_root.join(format!("hubris-src-{rev}"));
    if has_required_hubris_files(&checkout_dir)
        && git_head_rev(&checkout_dir)
            .as_deref()
            .is_some_and(|h| h.starts_with(&rev))
    {
        return Ok(checkout_dir);
    }

    // For short hashes in offline mode, allow reusing a unique cached checkout whose HEAD matches.
    if offline {
        if rev.len() < 40 {
            if let Ok(entries) = std::fs::read_dir(cache_root) {
                let mut cached_matches: Vec<(String, PathBuf)> = Vec::new();
                for entry in entries.flatten() {
                    let p = entry.path();
                    if p.is_dir() && has_required_hubris_files(&p) {
                        if let Some(head) = git_head_rev(&p) {
                            if head.starts_with(&rev) {
                                cached_matches.push((head, p));
                            }
                        }
                    }
                }
                if cached_matches.len() == 1 {
                    return Ok(cached_matches.pop().unwrap().1);
                }
                if cached_matches.len() > 1 {
                    let shas: Vec<&str> = cached_matches.iter().map(|(h, _)| h.as_str()).collect();
                    return Err(format!(
                        "ambiguous short hubris_rev `{rev}` matches multiple cached commits ({}); provide a longer prefix",
                        shas.join(", ")
                    ));
                }
            }
        }
        return Err(format!(
            "pinned Hubris kernel commit `{rev}` is not cached at `{}` (re-run without `--offline` to fetch it)",
            checkout_dir.display()
        ));
    }

    let _ = std::fs::create_dir_all(cache_root);
    let target_sha = if rev.len() == 40 {
        // Fast path for full 40-char SHA: shallow partial clone + direct OID fetch
        if !checkout_dir.join(".git").exists() {
            let st = Command::new("git")
                .args([
                    "clone",
                    "--no-checkout",
                    "--depth",
                    "1",
                    "--filter=blob:none",
                    "--sparse",
                    &cfg.kernel.hubris_git,
                    checkout_dir.to_str().unwrap(),
                ])
                .status()
                .map_err(|e| format!("failed to spawn git clone: {e}"))?;
            if !st.success() {
                return Err("git clone of oxidecomputer/hubris failed".into());
            }
        }

        let st = Command::new("git")
            .current_dir(&checkout_dir)
            .args(["fetch", "--depth", "1", "origin", &rev])
            .status()
            .map_err(|e| format!("git fetch failed: {e}"))?;
        if !st.success() {
            return Err(format!("failed to fetch pinned hubris rev `{rev}`"));
        }
        rev.clone()
    } else {
        // Short hash (7..=39 chars): fetch commit graph only (`--filter=tree:0`) so we can
        // resolve the prefix unambiguously across all commits without downloading full blobs.
        if !checkout_dir.join(".git").exists() {
            let st = Command::new("git")
                .args([
                    "clone",
                    "--no-checkout",
                    "--filter=tree:0",
                    "--sparse",
                    &cfg.kernel.hubris_git,
                    checkout_dir.to_str().unwrap(),
                ])
                .status()
                .map_err(|e| format!("failed to spawn git clone: {e}"))?;
            if !st.success() {
                return Err("git clone of oxidecomputer/hubris failed".into());
            }
        } else {
            let st = Command::new("git")
                .current_dir(&checkout_dir)
                .args(["fetch", "--filter=tree:0", "origin"])
                .status()
                .map_err(|e| format!("git fetch failed: {e}"))?;
            if !st.success() {
                return Err("git fetch of oxidecomputer/hubris failed".into());
            }
        }
        resolve_unambiguous_commit(&checkout_dir, &rev)?
    };

    let mut sparse = Command::new("git");
    sparse.current_dir(&checkout_dir);
    sparse.args(["sparse-checkout", "set"]);
    sparse.args(HUBRIS_SPARSE_PATHS);
    let st = sparse
        .status()
        .map_err(|e| format!("git sparse-checkout failed: {e}"))?;
    if !st.success() {
        return Err("git sparse-checkout of hubris sys/kern paths failed".into());
    }

    let co = Command::new("git")
        .current_dir(&checkout_dir)
        .args(["checkout", "--detach", &target_sha])
        .status()
        .map_err(|e| format!("git checkout failed: {e}"))?;
    if !co.success() {
        return Err(format!("failed to checkout pinned hubris rev `{target_sha}`"));
    }

    let actual = git_head_rev(&checkout_dir).unwrap_or_default();
    if actual != target_sha {
        return Err(format!(
            "hubris checkout HEAD `{actual}` does not match pinned rev `{target_sha}`"
        ));
    }

    Ok(checkout_dir)
}

/// Format `build_kconfig::KernelConfig` as RON consumed by upstream `sys/kern/build.rs`.
pub fn format_kconfig_ron(
    chip: &ChipConfig,
    layout: &PlannedLayout,
    actual_u_flash: MemRange,
    entry_addrs: &BTreeMap<String, u32>,
) -> Result<String, String> {
    // Collect all shared peripheral regions referenced by any task
    let mut used_periphs: BTreeSet<&str> = BTreeSet::new();
    for t in &layout.tasks {
        for p in &t.uses {
            used_periphs.insert(p.as_str());
        }
    }

    let mut ron = String::new();
    ron.push_str("(\n");
    ron.push_str("  features: [],\n");
    ron.push_str("  extern_regions: {},\n");

    // Tasks
    ron.push_str("  tasks: [\n");
    for t in &layout.tasks {
        let entry_pc = *entry_addrs
            .get(&t.symbol)
            .ok_or_else(|| format!("missing linked symbol `{}` for task `{}`", t.symbol, t.name))?;
        let entry_even = entry_pc & !1;
        if entry_even < actual_u_flash.base
            || entry_even >= actual_u_flash.base + actual_u_flash.size
        {
            return Err(format!(
                "task `{}` entry 0x{entry_even:08x} is outside userspace flash 0x{:08x}..0x{:08x}",
                t.name,
                actual_u_flash.base,
                actual_u_flash.base + actual_u_flash.size
            ));
        }
        let entry_offset = entry_even - actual_u_flash.base;

        ron.push_str("    (\n");
        ron.push_str("      owned_regions: {\n");
        // Shared userspace RX flash span (placed in owned_regions so upstream
        // sys/kern's `translate_address` resolves `entry_point` cleanly with 0 kernel edits!)
        ron.push_str(&format!(
            "        \"flash\": (base: {}, sizes: [{}], attributes: (read: true, write: false, execute: true, special_role: None)),\n",
            actual_u_flash.base, actual_u_flash.size
        ));
        ron.push_str(&format!(
            "        \"ram\": (base: {}, sizes: [{}], attributes: (read: true, write: true, execute: false, special_role: None)),\n",
            t.ram_base, t.ram_size
        ));
        ron.push_str("      },\n");

        let shared_list: Vec<String> = t.uses.iter().map(|p| format!("\"{p}\"")).collect();
        ron.push_str(&format!("      shared_regions: [{}],\n", shared_list.join(", ")));
        ron.push_str(&format!(
            "      entry_point: (region_name: \"flash\", offset: {}),\n",
            entry_offset
        ));
        ron.push_str(&format!(
            "      initial_stack: (region_name: \"ram\", offset: {}),\n",
            t.ram_size
        ));
        ron.push_str(&format!("      priority: {},\n", t.priority));
        ron.push_str(&format!("      start_at_boot: {},\n", t.start));
        ron.push_str("    ),\n");
    }
    ron.push_str("  ],\n");

    // Shared peripheral MMIO regions
    ron.push_str("  shared_regions: {\n");
    for pname in used_periphs {
        let p = chip.peripherals[pname];
        ron.push_str(&format!(
            "    \"{pname}\": (base: {}, size: {}, attributes: (read: true, write: true, execute: false, special_role: Some(Device))),\n",
            p.base, p.size
        ));
    }
    ron.push_str("  },\n");

    // IRQs
    ron.push_str("  irqs: {\n");
    for (&irq_num, &(task_idx, mask)) in &layout.irqs {
        ron.push_str(&format!(
            "    {irq_num}: (task_index: {task_idx}, notification: {mask}),\n"
        ));
    }
    ron.push_str("  },\n");
    ron.push_str(")\n");

    Ok(ron)
}

/// Generate and build the thin board-kernel binary crate linking upstream
/// `oxidecomputer/hubris/sys/kern` into `kernel_elf_out`.
#[allow(clippy::too_many_arguments)]
pub fn build_kernel_elf(
    cfg: &HubrisConfig,
    chip: &ChipConfig,
    layout: &PlannedLayout,
    actual_u_flash: MemRange,
    entry_addrs: &BTreeMap<String, u32>,
    hubris_dir: &Path,
    build_dir: &Path,
    profile: &str,
    toolchain: Option<&str>,
    offline: bool,
) -> Result<PathBuf, String> {
    let kernel_init_addr = *entry_addrs.get(&layout.kernel_init_symbol).ok_or_else(|| {
        format!(
            "missing linked symbol `{}` for #[kernel_init]",
            layout.kernel_init_symbol
        )
    })?;
    let kernel_init_thumb = kernel_init_addr | 1;

    let kconfig_ron = format_kconfig_ron(chip, layout, actual_u_flash, entry_addrs)?;
    std::fs::write(build_dir.join("kconfig.ron"), &kconfig_ron)
        .map_err(|e| format!("failed to write kconfig.ron: {e}"))?;

    // Compute deterministic 64-bit image ID from kconfig
    let mut image_id: u64 = 0xcbf29ce484222325;
    for b in kconfig_ron.as_bytes() {
        image_id ^= *b as u64;
        image_id = image_id.wrapping_mul(0x100000001b3);
    }

    let kern_crate_dir = build_dir.join("kern-crate");
    std::fs::create_dir_all(kern_crate_dir.join("src"))
        .map_err(|e| format!("failed to create kern-crate dir: {e}"))?;

    let kern_path = hubris_dir
        .join("sys/kern")
        .canonicalize()
        .map_err(|e| format!("failed to canonicalize hubris sys/kern: {e}"))?;

    let custom_profile_block = if profile != "dev" && profile != "release" {
        format!("\n[profile.{profile}]\ninherits = \"release\"\n")
    } else {
        String::new()
    };

    // Cargo.toml for the thin kernel binary crate (independent workspace!)
    let cargo_toml = format!(
        r#"[workspace]

[package]
name = "hubris-monolith-kernel-bin"
version = "0.1.0"
edition = "2024"

[dependencies]
kern = {{ path = {kern_path:?} }}

[profile.dev]
opt-level = "z"
debug = 2
debug-assertions = true
overflow-checks = true
panic = "abort"

[profile.release]
opt-level = "z"
lto = true
codegen-units = 1
debug = 2
panic = "abort"
{custom_profile_block}"#,
        kern_path = kern_path.display().to_string(),
    );
    write_if_changed(&kern_crate_dir.join("Cargo.toml"), &cargo_toml)?;

    // Linker script placing kernel in K_FLASH / K_RAM
    let k_flash = layout.kernel_flash;
    let k_ram = layout.kernel_ram;
    let k_stack = cfg.kernel.stack.max(layout.kernel_init_statics_bytes as u32 + 512);
    let kernel_ld = format!(
        r#"MEMORY {{
    FLASH : ORIGIN = 0x{f_base:08x}, LENGTH = 0x{f_size:08x}
    RAM   : ORIGIN = 0x{r_base:08x}, LENGTH = 0x{r_size:08x}
}}

ENTRY(Reset)

SECTIONS {{
    .vector_table : ALIGN(4) {{
        KEEP(*(.vector_table))
    }} > FLASH

    .text : ALIGN(4) {{
        *(.text .text.*)
    }} > FLASH

    .rodata : ALIGN(4) {{
        *(.rodata .rodata.*)
    }} > FLASH

    .data : ALIGN(4) {{
        __sdata = .;
        *(.data .data.*)
        . = ALIGN(4);
        __edata = .;
    }} > RAM AT > FLASH
    __sidata = LOADADDR(.data);

    .bss (NOLOAD) : ALIGN(4) {{
        __sbss = .;
        *(.bss .bss.*)
        . = ALIGN(4);
        __ebss = .;
    }} > RAM

    /* Kernel MSP stack bounds (Hubris sets MSPLIM = _stack_base on ARMv8-M!) */
    _stack_base = ALIGN(__ebss, 8);
    __stack_top = ORIGIN(RAM) + LENGTH(RAM);

    /DISCARD/ : {{
        *(.ARM.exidx .ARM.exidx.*)
        *(.ARM.extab .ARM.extab.*)
    }}
}}

ASSERT((__ebss + {k_stack}) <= __stack_top, "kernel RAM too small for kernel .data/.bss + stack");
"#,
        f_base = k_flash.base,
        f_size = k_flash.size,
        r_base = k_ram.base,
        r_size = k_ram.size,
    );
    let ld_path = kern_crate_dir.join("kernel.ld");
    write_if_changed(&ld_path, &kernel_ld)?;

    let enable_fpu = chip.target.ends_with("eabihf");
    let fpu_code = if enable_fpu {
        r#"
    // Enable Cortex-M FPU (CP10 & CP11 full access in SCB->CPACR)
    unsafe {
        let cpacr = 0xE000_ED88 as *mut u32;
        cpacr.write_volatile(cpacr.read_volatile() | (0xF << 20));
        core::arch::asm!("dsb", "isb", options(nomem, nostack));
    }
"#
    } else {
        ""
    };

    let is_v6m = chip.mpu == crate::config::MpuKind::Armv6M;
    let hardfault_decl = if is_v6m {
        "    fn HardFault() -> !;\n"
    } else {
        ""
    };
    let hardfault_fn = if is_v6m {
        ""
    } else {
        r#"
#[unsafe(no_mangle)]
pub unsafe extern "C" fn HardFault() -> ! {
    loop {
        unsafe { core::arch::asm!("bkpt #0", options(nomem, nostack)) };
    }
}
"#
    };
    let irq_count = chip.irqs as usize;
    let main_rs = format!(
        r#"#![no_std]
#![no_main]

use core::mem::MaybeUninit;

// Ensure `kern` is linked (it provides SVCall, PendSV, SysTick, Faults,
// DefaultHandler, and the kernel panic_handler).
extern crate kern;

#[repr(C)]
struct KernelConfig {{
    tick_divisor: u32,
}}

unsafe extern "C" {{
    static __stack_top: u32;
    static mut __sbss: u32;
    static mut __ebss: u32;
    static mut __sdata: u32;
    static mut __edata: u32;
    static __sidata: u32;

{hardfault_decl}    fn MemoryManagement() -> !;
    fn BusFault() -> !;
    fn UsageFault() -> !;
    fn SVCall();
    fn PendSV();
    fn SysTick();
    fn DefaultHandler();
}}
{hardfault_fn}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn Reset() -> ! {{
    // 1. Zero kernel .bss and copy kernel .data from Flash
    unsafe {{
        let mut p = &raw mut __sbss;
        let end = &raw mut __ebss;
        while p < end {{
            p.write_volatile(0);
            p = p.add(1);
        }}
        let mut src = &raw const __sidata;
        let mut dst = &raw mut __sdata;
        let dend = &raw mut __edata;
        while dst < dend {{
            dst.write_volatile(src.read());
            src = src.add(1);
            dst = dst.add(1);
        }}
    }}
{fpu_code}
    // 2. Run user's #[kernel_init] in privileged mode on kernel MSP stack
    let cfg = unsafe {{
        let mut out = MaybeUninit::<KernelConfig>::uninit();
        let init_fn: extern "C" fn(*mut KernelConfig) =
            core::mem::transmute(0x{kernel_init_thumb:08x}usize);
        init_fn(out.as_mut_ptr());
        out.assume_init()
    }};

    // 3. Hand off to unmodified upstream Hubris kernel!
    unsafe {{
        kern::startup::start_kernel(cfg.tick_divisor)
    }}
}}

#[repr(C)]
#[derive(Copy, Clone)]
union Vector {{
    handler: unsafe extern "C" fn(),
    noreturn_handler: unsafe extern "C" fn() -> !,
    stack_top: *const u32,
    reserved: u32,
}}

unsafe impl Sync for Vector {{}}

const TOTAL_VECTORS: usize = 16 + {irq_count};

#[unsafe(link_section = ".vector_table")]
#[used]
static VECTOR_TABLE: [Vector; TOTAL_VECTORS] = {{
    let mut table = [Vector {{ handler: DefaultHandler }}; TOTAL_VECTORS];
    table[0] = Vector {{ stack_top: &raw const __stack_top }};
    table[1] = Vector {{ noreturn_handler: Reset }};
    table[2] = Vector {{ handler: DefaultHandler }}; // NMI
    table[3] = Vector {{ noreturn_handler: HardFault }};
    table[4] = Vector {{ noreturn_handler: MemoryManagement }};
    table[5] = Vector {{ noreturn_handler: BusFault }};
    table[6] = Vector {{ noreturn_handler: UsageFault }};
    table[7] = Vector {{ reserved: 0 }};
    table[8] = Vector {{ reserved: 0 }};
    table[9] = Vector {{ reserved: 0 }};
    table[10] = Vector {{ reserved: 0 }};
    table[11] = Vector {{ handler: SVCall }};
    table[12] = Vector {{ reserved: 0 }};
    table[13] = Vector {{ reserved: 0 }};
    table[14] = Vector {{ handler: PendSV }};
    table[15] = Vector {{ handler: SysTick }};
    table
}};
"#
    );
    write_if_changed(&kern_crate_dir.join("src/main.rs"), &main_rs)?;

    // Build the kernel binary with HUBRIS_KCONFIG and HUBRIS_IMAGE_ID
    let rustflags = format!(
        "-C link-arg=--nmagic -C link-arg=-T{} -C linker=rust-lld -C linker-flavor=ld.lld",
        ld_path.display()
    );
    let mut cmd = Command::new("cargo");
    if let Some(tc) = toolchain {
        cmd.arg(format!("+{tc}"));
    }
    cmd.arg("build")
        .arg("--manifest-path")
        .arg(kern_crate_dir.join("Cargo.toml"));
    if profile == "release" {
        cmd.arg("--release");
    } else if profile != "dev" {
        cmd.arg("--profile").arg(profile);
    }
    cmd.arg("--target").arg(&chip.target);
    if offline {
        cmd.arg("--offline");
    }
    cmd.env("HUBRIS_KCONFIG", &kconfig_ron)
        .env("HUBRIS_IMAGE_ID", image_id.to_string())
        .env("RUSTFLAGS", rustflags);

    let st = cmd
        .status()
        .map_err(|e| format!("failed to spawn cargo build for kernel: {e}"))?;
    if !st.success() {
        return Err("building Hubris kernel failed".into());
    }

    let profile_dir = if profile == "dev" { "debug" } else { profile };
    let elf_path = kern_crate_dir
        .join("target")
        .join(&chip.target)
        .join(profile_dir)
        .join("hubris-monolith-kernel-bin");
    if !elf_path.exists() {
        return Err(format!("expected kernel ELF not found: {}", elf_path.display()));
    }
    Ok(elf_path)
}

fn write_if_changed(path: &Path, contents: &str) -> Result<(), String> {
    if let Ok(existing) = std::fs::read_to_string(path) {
        if existing == contents {
            return Ok(());
        }
    }
    std::fs::write(path, contents)
        .map_err(|e| format!("failed to write {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output()
            .expect("git failed to spawn");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[test]
    fn resolve_short_commit_unique_missing_and_ambiguous() {
        let tmp = std::env::temp_dir().join(format!(
            "hubris-monolith-git-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        git(&tmp, &["init", "-q"]);
        let mut shas = Vec::new();
        for i in 0..20 {
            std::fs::write(tmp.join("f.txt"), format!("commit {i}\n")).unwrap();
            git(&tmp, &["add", "f.txt"]);
            git(&tmp, &["commit", "-q", "-m", &format!("c{i}")]);
            shas.push(git(&tmp, &["rev-parse", "HEAD"]));
        }

        // Unique 7-char prefix resolves to exact 40-char SHA
        let target = &shas[0];
        let resolved = resolve_unambiguous_commit(&tmp, &target[..7]).unwrap();
        assert_eq!(resolved, *target);

        // Missing hash fails cleanly
        let err = resolve_unambiguous_commit(&tmp, "deadbeef0123").unwrap_err();
        assert!(err.contains("not found"), "unexpected error: {err}");

        // Find a 1-char hex prefix shared by at least 2 of the 20 commits (guaranteed by pigeonhole!)
        let mut counts = BTreeMap::<char, usize>::new();
        for s in &shas {
            *counts.entry(s.chars().next().unwrap()).or_default() += 1;
        }
        let dup_prefix = counts
            .into_iter()
            .find(|(_, c)| *c >= 2)
            .map(|(ch, _)| ch.to_string())
            .expect("20 commits must have a colliding 1-hex-char prefix");
        let err = resolve_unambiguous_commit(&tmp, &dup_prefix).unwrap_err();
        assert!(err.contains("ambiguous"), "unexpected error: {err}");

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
