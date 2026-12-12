//! Validates Hubris application invariants and computes an MPU-compliant
//! memory layout for kernel, shared userspace Flash, and per-task RAM regions.

use std::collections::{BTreeMap, HashSet};

use crate::config::{ChipConfig, HubrisConfig, MemRange, MpuKind};
use crate::elf_meta::{RamMode, TaskPriority, UserspaceMeta};

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct PlannedTask {
    pub index: usize,
    pub name: String,
    pub symbol: String,
    pub priority: u8,
    pub is_idle: bool,
    pub start: bool,
    pub statics_bytes: u64,
    pub call_stack_bytes: u64,
    pub ram_base: u32,
    pub ram_size: u32,
    pub uses: Vec<String>,
    pub irqs: Vec<(u32, u32)>, // (irq_num, notification_mask)
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct PlannedLayout {
    pub kernel_flash: MemRange,
    pub kernel_ram: MemRange,
    pub userspace_flash: MemRange,
    pub shared_ram: Option<MemRange>,
    pub tasks: Vec<PlannedTask>,
    pub kernel_init_symbol: String,
    pub kernel_init_statics_bytes: u64,
    pub irqs: BTreeMap<u32, (usize, u32)>, // irq_num -> (task_index, mask)
}

pub fn align_up_u32(val: u32, align: u32) -> u32 {
    let a = align.max(1);
    (val + a - 1) & !(a - 1)
}

pub fn mpu_align_size(mpu: MpuKind, min_size: u32) -> u32 {
    let sz = min_size.max(32);
    match mpu {
        MpuKind::Armv8M => align_up_u32(sz, 32),
        MpuKind::Armv7M | MpuKind::Armv6M => sz.next_power_of_two(),
    }
}

pub fn mpu_align_base(mpu: MpuKind, addr: u32, size: u32) -> u32 {
    match mpu {
        MpuKind::Armv8M => align_up_u32(addr, 32),
        MpuKind::Armv7M | MpuKind::Armv6M => align_up_u32(addr, size.max(32)),
    }
}

pub fn plan_layout(
    cfg: &HubrisConfig,
    chip: &ChipConfig,
    meta: &UserspaceMeta,
    kernel_flash_size: u32,
    kernel_ram_size: u32,
    userspace_flash_size: u32,
) -> Result<PlannedLayout, String> {
    // 1. Validate exactly one #[kernel_init]
    if meta.kernel_init_symbols.is_empty() {
        return Err(
            "missing required `#[hubris_monolith::kernel_init]` function!\n\
             Define one board init function returning `hubris_monolith::KernelConfig`, e.g.:\n\
               #[hubris_monolith::kernel_init]\n\
               fn board_init() -> hubris_monolith::KernelConfig {\n\
                   hubris_monolith::KernelConfig { tick_divisor: 25_000 }\n\
               }"
                .into(),
        );
    }
    if meta.kernel_init_symbols.len() > 1 {
        return Err(format!(
            "found {} `#[kernel_init]` functions; expected exactly 1",
            meta.kernel_init_symbols.len()
        ));
    }
    let kernel_init_symbol = meta.kernel_init_symbols[0].clone();

    // 2. Validate exactly one idle task & unique task names
    let idle_count = meta
        .tasks
        .iter()
        .filter(|t| t.priority == TaskPriority::Idle)
        .count();
    if idle_count != 1 {
        return Err(format!(
            "expected exactly 1 task with `priority = \"idle\"`, found {idle_count}"
        ));
    }

    let mut seen_names = HashSet::new();
    let mut max_normal_prio: u8 = 0;
    let mut has_normal_task = false;
    for t in &meta.tasks {
        if !seen_names.insert(t.name.clone()) {
            return Err(format!("duplicate task name `{}`", t.name));
        }
        if let TaskPriority::Numeric(p) = t.priority {
            has_normal_task = true;
            max_normal_prio = max_normal_prio.max(p);
        }
    }
    let idle_prio = if has_normal_task {
        max_normal_prio
            .checked_add(1)
            .ok_or("cannot assign idle priority above 255")?
    } else {
        0
    };

    // 3. Assign deterministic task indices: sorted by (resolved priority asc, name asc)
    let mut ordered: Vec<(u8, bool, &crate::elf_meta::TaskDecl)> = meta
        .tasks
        .iter()
        .map(|t| match t.priority {
            TaskPriority::Numeric(p) => (p, false, t),
            TaskPriority::Idle => (idle_prio, true, t),
        })
        .collect();
    ordered.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.2.name.cmp(&b.2.name)));

    // 4. Validate peripherals, IRQs, MPU region count, and stack/RAM sizes
    let mut irq_owners: BTreeMap<u32, (usize, u32)> = BTreeMap::new();
    let mut planned: Vec<PlannedTask> = Vec::with_capacity(ordered.len());

    for (task_idx, (prio, is_idle, decl)) in ordered.into_iter().enumerate() {
        for p in &decl.uses {
            if !chip.peripherals.contains_key(p) {
                return Err(format!(
                    "task `{}` requests unknown peripheral `{p}` (not defined in chip `{}`)",
                    decl.name, chip.name
                ));
            }
        }
        // MPU region count: 1 Null + 1 Flash + 1 RAM + uses.len() <= 8
        let total_regions = 3 + decl.uses.len();
        if total_regions > 8 {
            return Err(format!(
                "task `{}` requires {total_regions} MPU regions (maximum 8 on Cortex-M)",
                decl.name
            ));
        }

        let mut task_irqs = Vec::new();
        for binding in &decl.interrupts {
            let Some(&irq_num) = chip.interrupts.get(&binding.irq_name) else {
                return Err(format!(
                    "task `{}` binds unknown interrupt `{}` (not defined in chip `{}`)",
                    decl.name, binding.irq_name, chip.name
                ));
            };
            if irq_num >= chip.irqs {
                return Err(format!(
                    "interrupt `{}` ({irq_num}) exceeds chip `{}` IRQ count ({})",
                    binding.irq_name, chip.name, chip.irqs
                ));
            }
            if let Some((prev_task, _)) = irq_owners.insert(irq_num, (task_idx, binding.mask)) {
                return Err(format!(
                    "interrupt `{}` ({irq_num}) claimed by both task #{prev_task} and `{}`",
                    binding.irq_name, decl.name
                ));
            }
            task_irqs.push((irq_num, binding.mask));
        }

        // Compute MPU-aligned RAM size
        let (ram_size, call_stack_bytes) = match decl.ram_mode {
            RamMode::Stack => {
                let raw = decl.ram_bytes + decl.statics_bytes;
                let aligned = mpu_align_size(chip.mpu, raw as u32);
                let actual_call_stack = (aligned as u64).saturating_sub(decl.statics_bytes);
                (aligned, actual_call_stack)
            }
            RamMode::TotalRam => {
                if decl.ram_bytes < decl.statics_bytes + cfg.min_stack {
                    return Err(format!(
                        "task `{}` specifies `ram = {}`, which is too small for its statics ({} B) + minimum stack ({} B) = {} B",
                        decl.name,
                        decl.ram_bytes,
                        decl.statics_bytes,
                        cfg.min_stack,
                        decl.statics_bytes + cfg.min_stack,
                    ));
                }
                let aligned = mpu_align_size(chip.mpu, decl.ram_bytes as u32);
                if aligned as u64 != decl.ram_bytes {
                    return Err(format!(
                        "task `{}` specifies `ram = {}`, which is not a valid {:?} MPU region size (next valid: {aligned})",
                        decl.name, decl.ram_bytes, chip.mpu
                    ));
                }
                (aligned, decl.ram_bytes - decl.statics_bytes)
            }
        };

        planned.push(PlannedTask {
            index: task_idx,
            name: decl.name.clone(),
            symbol: decl.symbol.clone(),
            priority: prio,
            is_idle,
            start: decl.start,
            statics_bytes: decl.statics_bytes,
            call_stack_bytes,
            ram_base: 0,
            ram_size,
            uses: decl.uses.clone(),
            irqs: task_irqs,
        });
    }

    // 5. Partition Flash: [Kernel Flash][Userspace RX Flash (MPU-aligned)]
    let k_flash_size = align_up_u32(kernel_flash_size.max(32), 32);
    let kernel_flash = MemRange {
        base: chip.flash.base,
        size: k_flash_size,
    };
    let u_flash_size = mpu_align_size(chip.mpu, userspace_flash_size.max(32));
    let u_flash_base = mpu_align_base(chip.mpu, kernel_flash.base + kernel_flash.size, u_flash_size);
    let flash_end = chip.flash.base + chip.flash.size;
    if u_flash_base.saturating_add(u_flash_size) > flash_end {
        return Err(format!(
            "out of chip flash: kernel (0x{k_flash_size:x} B) + userspace (0x{u_flash_size:x} B at 0x{u_flash_base:08x}) exceeds 0x{flash_end:08x}"
        ));
    }
    let userspace_flash = MemRange {
        base: u_flash_base,
        size: u_flash_size,
    };

    // 6. Partition RAM: [Kernel RAM][Task RAMs (sorted largest-first for tight MPU packing)]
    let k_ram_size = align_up_u32(kernel_ram_size.max(32), 32);
    let kernel_ram = MemRange {
        base: chip.ram.base,
        size: k_ram_size,
    };

    let mut ram_order: Vec<usize> = (0..planned.len()).collect();
    ram_order.sort_by(|&a, &b| planned[b].ram_size.cmp(&planned[a].ram_size));

    let mut ram_cursor = kernel_ram.base + kernel_ram.size;
    let ram_end = chip.ram.base + chip.ram.size;

    for idx in ram_order {
        let sz = planned[idx].ram_size;
        let base = mpu_align_base(chip.mpu, ram_cursor, sz);
        if base + sz > ram_end {
            return Err(format!(
                "out of chip RAM placing task `{}` ({sz} B at 0x{base:08x} exceeds 0x{ram_end:08x})",
                planned[idx].name
            ));
        }
        planned[idx].ram_base = base;
        ram_cursor = base + sz;
    }

    Ok(PlannedLayout {
        kernel_flash,
        kernel_ram,
        userspace_flash,
        shared_ram: None,
        tasks: planned,
        kernel_init_symbol,
        kernel_init_statics_bytes: meta.kernel_init_statics_bytes,
        irqs: irq_owners,
    })
}
