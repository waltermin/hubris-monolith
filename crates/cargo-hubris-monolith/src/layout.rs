//! Validates Hubris application invariants and computes an MPU-compliant
//! memory layout for kernel, shared userspace Flash, and per-task RAM regions.

use std::collections::{BTreeMap, HashSet};

use crate::config::{ChipConfig, HubrisConfig, MemRange, MpuKind};
use crate::elf_meta::{RamMode, TaskKind, UserspaceMeta};

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct PlannedTask {
    pub index: usize,
    pub name: String,
    pub kind: TaskKind,
    pub symbol: String,
    pub priority: u8,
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

    // 2. Validate exactly one supervisor, exactly one idle task, unique names, and valid priorities
    let supervisor_count = meta
        .tasks
        .iter()
        .filter(|t| t.kind == TaskKind::Supervisor)
        .count();
    if supervisor_count != 1 {
        return Err(format!(
            "expected exactly 1 task with `kind = \"supervisor\"`, found {supervisor_count}"
        ));
    }

    let idle_count = meta
        .tasks
        .iter()
        .filter(|t| t.kind == TaskKind::Idle)
        .count();
    if idle_count != 1 {
        return Err(format!(
            "expected exactly 1 task with `kind = \"idle\"`, found {idle_count}"
        ));
    }

    let mut seen_names = HashSet::new();
    let mut max_normal_prio: u8 = 0;
    for t in &meta.tasks {
        if !seen_names.insert(t.name.clone()) {
            return Err(format!("duplicate task name `{}`", t.name));
        }
        match t.kind {
            TaskKind::Supervisor => {
                if !t.start {
                    return Err(format!("supervisor task `{}` must have `start = true`", t.name));
                }
                if t.priority != Some(0) {
                    return Err(format!(
                        "supervisor task `{}` must have `priority = 0`, got {:?}",
                        t.name, t.priority
                    ));
                }
            }
            TaskKind::Idle => {
                if !t.start {
                    return Err(format!("idle task `{}` must have `start = true`", t.name));
                }
                if t.priority.is_some() {
                    return Err(format!(
                        "idle task `{}` cannot specify an explicit priority",
                        t.name
                    ));
                }
            }
            TaskKind::Task => {
                let Some(p) = t.priority else {
                    return Err(format!("task `{}` is missing required `priority`", t.name));
                };
                if p == 0 || p > 254 {
                    return Err(format!(
                        "task `{}` priority must be 1..=254 (0 is reserved for supervisor), got {p}",
                        t.name
                    ));
                }
                max_normal_prio = max_normal_prio.max(p);
            }
        }
    }
    // Idle is always strictly lower priority than supervisor (0) and every normal task (1..=254)
    let idle_prio = max_normal_prio
        .checked_add(1)
        .ok_or("cannot assign idle priority above 255")?;

    // 3. Assign deterministic task indices:
    //    - Index 0 is ALWAYS the supervisor (priority 0)
    //    - Remaining tasks sorted by (resolved priority asc, name asc)
    let mut ordered: Vec<(u8, &crate::elf_meta::TaskDecl)> = meta
        .tasks
        .iter()
        .map(|t| match t.kind {
            TaskKind::Supervisor => (0, t),
            TaskKind::Task => (t.priority.unwrap(), t),
            TaskKind::Idle => (idle_prio, t),
        })
        .collect();
    ordered.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.name.cmp(&b.1.name)));
    debug_assert_eq!(ordered[0].1.kind, TaskKind::Supervisor);

    // 4. Validate peripherals, IRQs, MPU region count, and stack/RAM sizes
    let mut irq_owners: BTreeMap<u32, (usize, u32)> = BTreeMap::new();
    let mut planned: Vec<PlannedTask> = Vec::with_capacity(ordered.len());

    for (task_idx, (prio, decl)) in ordered.into_iter().enumerate() {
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
            kind: decl.kind,
            symbol: decl.symbol.clone(),
            priority: prio,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ChipConfig, HubrisConfig, KernelBuildConfig};
    use crate::elf_meta::{IrqBinding, TaskDecl};
    use std::path::Path;

    fn test_cfg_and_chip() -> (HubrisConfig, ChipConfig) {
        let chip_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../chips/mps2-an505.toml");
        let cfg = HubrisConfig {
            name: "test".into(),
            chip: chip_path.display().to_string(),
            min_stack: 256,
            shared_statics: vec![],
            kernel: KernelBuildConfig {
                hubris_git: String::new(),
                hubris_rev: Some("bbc8ffc19204b000065845e725244f6d672560dc".into()),
                hubris_path: None,
                stack: 2048,
                flash: None,
                ram: None,
            },
        };
        let chip = ChipConfig::load(&cfg.chip, Path::new(".")).unwrap();
        (cfg, chip)
    }

    fn make_task(name: &str, kind: TaskKind, priority: Option<u8>) -> TaskDecl {
        TaskDecl {
            name: name.into(),
            kind,
            symbol: format!("__hubris_task_{name}"),
            priority,
            ram_mode: RamMode::Stack,
            ram_bytes: 512,
            start: true,
            uses: vec![],
            interrupts: vec![],
            statics_bytes: 0,
        }
    }

    fn meta_with(tasks: Vec<TaskDecl>) -> UserspaceMeta {
        UserspaceMeta {
            tasks,
            kernel_init_symbols: vec!["__hubris_kernel_init".into()],
            kernel_init_statics_bytes: 0,
        }
    }

    #[test]
    fn requires_exactly_one_supervisor() {
        let (cfg, chip) = test_cfg_and_chip();
        let meta = meta_with(vec![
            make_task("worker", TaskKind::Task, Some(1)),
            make_task("idle", TaskKind::Idle, None),
        ]);
        let err = plan_layout(&cfg, &chip, &meta, 4096, 4096, 4096).unwrap_err();
        assert!(err.contains("supervisor"), "unexpected error: {err}");

        let meta_dup = meta_with(vec![
            make_task("sup1", TaskKind::Supervisor, Some(0)),
            make_task("sup2", TaskKind::Supervisor, Some(0)),
            make_task("idle", TaskKind::Idle, None),
        ]);
        let err = plan_layout(&cfg, &chip, &meta_dup, 4096, 4096, 4096).unwrap_err();
        assert!(err.contains("supervisor"), "unexpected error: {err}");
    }

    #[test]
    fn rejects_normal_task_at_priority_zero() {
        let (cfg, chip) = test_cfg_and_chip();
        let meta = meta_with(vec![
            make_task("jefe", TaskKind::Supervisor, Some(0)),
            make_task("worker", TaskKind::Task, Some(0)),
            make_task("idle", TaskKind::Idle, None),
        ]);
        let err = plan_layout(&cfg, &chip, &meta, 4096, 4096, 4096).unwrap_err();
        assert!(err.contains("1..=254"), "unexpected error: {err}");
    }

    #[test]
    fn supervisor_is_always_index_zero_and_idle_is_lowest_priority() {
        let (cfg, chip) = test_cfg_and_chip();
        let mut uart = make_task("uart", TaskKind::Task, Some(1));
        uart.interrupts = vec![
            IrqBinding { irq_name: "UART0_RX".into(), mask: 1 },
            IrqBinding { irq_name: "UART0_TX".into(), mask: 1 },
        ];
        let meta = meta_with(vec![
            make_task("idle", TaskKind::Idle, None),
            make_task("worker", TaskKind::Task, Some(3)),
            uart,
            make_task("zzz_jefe", TaskKind::Supervisor, Some(0)),
        ]);
        let layout = plan_layout(&cfg, &chip, &meta, 4096, 4096, 4096).unwrap();

        assert_eq!(layout.tasks.len(), 4);
        assert_eq!(layout.tasks[0].name, "zzz_jefe");
        assert_eq!(layout.tasks[0].index, 0);
        assert_eq!(layout.tasks[0].priority, 0);
        assert_eq!(layout.tasks[0].kind, TaskKind::Supervisor);

        assert_eq!(layout.tasks[1].name, "uart");
        assert_eq!(layout.tasks[1].priority, 1);

        assert_eq!(layout.tasks[2].name, "worker");
        assert_eq!(layout.tasks[2].priority, 3);

        assert_eq!(layout.tasks[3].name, "idle");
        assert_eq!(layout.tasks[3].priority, 4);
        assert_eq!(layout.tasks[3].kind, TaskKind::Idle);

        // Both UART0_RX (32) and UART0_TX (33) share notification mask 1 on task #1
        assert_eq!(layout.irqs.get(&32), Some(&(1, 1)));
        assert_eq!(layout.irqs.get(&33), Some(&(1, 1)));
    }

    #[test]
    fn supervisor_plus_idle_only_assigns_idle_priority_one() {
        let (cfg, chip) = test_cfg_and_chip();
        let meta = meta_with(vec![
            make_task("jefe", TaskKind::Supervisor, Some(0)),
            make_task("idle", TaskKind::Idle, None),
        ]);
        let layout = plan_layout(&cfg, &chip, &meta, 4096, 4096, 4096).unwrap();
        assert_eq!(layout.tasks[0].priority, 0);
        assert_eq!(layout.tasks[1].priority, 1);
    }
}
