mod config;
mod elf_merge;
mod elf_meta;
mod init;
mod kernel_build;
mod layout;
mod update_check;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use clap::{Args, Parser, Subcommand};
use config::{ChipConfig, HubrisConfig, MemRange};
use layout::{PlannedLayout, align_up_u32, mpu_align_size};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
struct KernelSizeCache {
    flash_used: u32,
    ram_used: u32,
    flash_reserved: u32,
    ram_reserved: u32,
}

impl KernelSizeCache {
    fn load(path: &Path) -> Option<Self> {
        let src = std::fs::read_to_string(path).ok()?;
        serde_json::from_str(&src).ok()
    }

    fn save(&self, path: &Path) {
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(path, json);
        }
    }
}

#[derive(Parser)]
#[command(
    name = "cargo-hubris-monolith",
    bin_name = "cargo hubris-monolith",
    version,
    about = "An ergonomic build system for Oxide's Hubris OS."
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Build the kernel and userspace into a single firmware ELF
    Build(CommonArgs),
    /// Build userspace and print the planned memory map
    Size(CommonArgs),
    /// Create a new project in a new directory
    New(NewArgs),
    /// Initialize a new project in an existing directory
    Init(InitArgs),
}

#[derive(Args)]
struct NewArgs {
    /// Directory path for the new project
    path: PathBuf,

    /// Set the package/image name (defaults to directory name)
    #[arg(long)]
    name: Option<String>,

    /// Do not initialize a new git repository
    #[arg(long)]
    no_git: bool,
}

#[derive(Args)]
struct InitArgs {
    /// Directory path to initialize (defaults to current directory)
    #[arg(default_value = ".")]
    path: PathBuf,

    /// Set the package/image name (defaults to directory name)
    #[arg(long)]
    name: Option<String>,

    /// Do not initialize a new git repository
    #[arg(long)]
    no_git: bool,
}

#[derive(Args)]
struct CommonArgs {
    /// Path to user firmware Cargo.toml
    #[arg(long, default_value = "Cargo.toml")]
    manifest_path: PathBuf,

    /// Path to Hubris.toml (defaults to alongside Cargo.toml)
    #[arg(long)]
    hubris_toml: Option<PathBuf>,

    /// Local oxidecomputer/hubris checkout override
    #[arg(long)]
    hubris_path: Option<PathBuf>,

    /// Cargo profile for userspace (default: release)
    #[arg(long, default_value = "release")]
    profile: String,

    /// Rustup toolchain override (defaults to active / rust-toolchain.toml)
    #[arg(long)]
    toolchain: Option<String>,

    /// Pass --offline to cargo invocations
    #[arg(long)]
    offline: bool,

    /// Output merged firmware ELF path
    #[arg(short, long)]
    output: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Build,
    Size,
}

fn find_llvm_tools(
    toolchain: Option<&str>,
    project_dir: &Path,
) -> Result<(PathBuf, PathBuf), String> {
    let mut cmd = Command::new("rustc");
    cmd.current_dir(project_dir);
    if let Some(tc) = toolchain {
        cmd.arg(format!("+{tc}"));
    }
    cmd.args(["--print", "sysroot"]);
    let out = cmd.output().map_err(|e| format!("rustc failed: {e}"))?;
    let sysroot = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());

    let mut vcmd = Command::new("rustc");
    vcmd.current_dir(project_dir);
    if let Some(tc) = toolchain {
        vcmd.arg(format!("+{tc}"));
    }
    vcmd.arg("-vV");
    let vout = vcmd
        .output()
        .map_err(|e| format!("rustc -vV failed: {e}"))?;
    let host = String::from_utf8_lossy(&vout.stdout)
        .lines()
        .find_map(|l| l.strip_prefix("host: "))
        .ok_or("failed to detect rustc host triple")?
        .trim()
        .to_string();

    let tools_bin = sysroot.join("lib/rustlib").join(&host).join("bin");
    Ok((sysroot, tools_bin))
}

fn find_compiler_builtins(sysroot: &Path, target: &str) -> Result<PathBuf, String> {
    let dir = sysroot.join("lib/rustlib").join(target).join("lib");
    let entries =
        std::fs::read_dir(&dir).map_err(|e| format!("failed to read {}: {e}", dir.display()))?;
    for e in entries.flatten() {
        let name = e.file_name();
        let s = name.to_string_lossy();
        if s.starts_with("libcompiler_builtins-") && s.ends_with(".rlib") {
            return Ok(e.path());
        }
    }
    Err(format!(
        "could not find libcompiler_builtins*.rlib in {}",
        dir.display()
    ))
}

fn link_userspace(
    tools_bin: &Path,
    sysroot: &Path,
    chip: &ChipConfig,
    layout: &PlannedLayout,
    userspace_obj: &Path,
    build_dir: &Path,
) -> Result<PathBuf, String> {
    let ld_path = build_dir.join("userspace.ld");
    let mut ld = String::new();
    ld.push_str(&format!(
        "MEMORY {{\n    FLASH : ORIGIN = 0x{:08x}, LENGTH = 0x{:08x}\n}}\n\n",
        layout.userspace_flash.base, layout.userspace_flash.size
    ));

    // Provide link-time SHN_ABS symbols for `<task>::task_index()` and `num_tasks()`!
    ld.push_str(&format!("__hubris_num_tasks = {};\n", layout.tasks.len()));
    for t in &layout.tasks {
        ld.push_str(&format!("__hubris_task_id_{} = {};\n", t.name, t.index));
    }

    ld.push_str(
        r#"
SECTIONS {
    .text : ALIGN(4) {
        *(.text .text.*)
    } > FLASH

    .rodata : ALIGN(4) {
        *(.rodata .rodata.*)
        *(.hubris_abi_version .hubris_abi_version.*)
    } > FLASH

    .data : ALIGN(4) {
        *(.data .data.*)
    } > FLASH

    .bss (NOLOAD) : ALIGN(4) {
        *(.bss .bss.*)
    } > FLASH

    /DISCARD/ : {
        *(.ARM.exidx .ARM.exidx.*)
        *(.ARM.extab .ARM.extab.*)
    }
}
"#,
    );
    std::fs::write(&ld_path, ld).map_err(|e| format!("failed to write userspace.ld: {e}"))?;

    let cb_rlib = find_compiler_builtins(sysroot, &chip.target)?;
    let out_elf = build_dir.join("userspace.elf");

    let mut cmd = Command::new(tools_bin.join("rust-lld"));
    cmd.args([
        "-flavor",
        "gnu",
        "--nmagic",
        "-T",
        ld_path.to_str().unwrap(),
        "--gc-sections",
        "-u",
        &layout.kernel_init_symbol,
        "-e",
        &layout.kernel_init_symbol,
    ]);
    for t in &layout.tasks {
        cmd.args(["-u", &t.symbol]);
    }
    cmd.arg(userspace_obj).arg(&cb_rlib).arg("-o").arg(&out_elf);

    let out = cmd
        .output()
        .map_err(|e| format!("failed to invoke rust-lld: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "linking userspace.elf failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(out_elf)
}

fn print_size_table(
    cfg: &HubrisConfig,
    chip: &ChipConfig,
    layout: &PlannedLayout,
    actual_u_flash: MemRange,
) {
    println!(
        "hubris-monolith image `{}` (chip: {}, target: {})",
        cfg.name, chip.name, chip.target
    );
    println!(
        "  FLASH: kernel 0x{:08x}..0x{:08x} ({} B), userspace RX 0x{:08x}..0x{:08x} ({} B)",
        layout.kernel_flash.base,
        layout.kernel_flash.base + layout.kernel_flash.size,
        layout.kernel_flash.size,
        actual_u_flash.base,
        actual_u_flash.base + actual_u_flash.size,
        actual_u_flash.size,
    );
    println!(
        "  RAM:   kernel 0x{:08x}..0x{:08x} ({} B)",
        layout.kernel_ram.base,
        layout.kernel_ram.base + layout.kernel_ram.size,
        layout.kernel_ram.size,
    );
    println!(
        "  INIT:  `{}` (temp MSP statics: {} B)",
        layout.kernel_init_symbol, layout.kernel_init_statics_bytes
    );
    println!("  TASKS ({}):", layout.tasks.len());
    println!(
        "    {:>2}  {:<16} {:<5} {:>4} {:>5}  {:<23} {:>7} {:>7} {:>7}",
        "ID", "NAME", "KIND", "PRIO", "START", "RAM REGION", "STATICS", "STACK", "TOTAL"
    );
    for t in &layout.tasks {
        let kind_s = match t.kind {
            elf_meta::TaskKind::Supervisor => "sup",
            elf_meta::TaskKind::Task => "task",
            elf_meta::TaskKind::Idle => "idle",
        };
        println!(
            "    {:>2}  {:<16} {:<5} {:>4} {:>5}  0x{:08x}..0x{:08x} {:>6}B {:>6}B {:>6}B",
            t.index,
            t.name,
            kind_s,
            t.priority,
            t.start,
            t.ram_base,
            t.ram_base + t.ram_size,
            t.statics_bytes,
            t.call_stack_bytes,
            t.ram_size,
        );
    }
}

fn run() -> Result<(), String> {
    // Support both `cargo hubris-monolith <subcmd>` and `cargo-hubris-monolith <subcmd>`
    let mut raw_args: Vec<String> = std::env::args().collect();
    if raw_args.get(1).map(|s| s.as_str()) == Some("hubris-monolith") {
        raw_args.remove(1);
    }
    let cli = Cli::parse_from(raw_args);
    let offline = match &cli.command {
        Commands::Build(a) | Commands::Size(a) => a.offline,
        Commands::New(_) | Commands::Init(_) => false,
    };
    let update_check = update_check::start(offline);
    let res = dispatch(cli);
    update_check.finish_and_notify();
    res
}

fn dispatch(cli: Cli) -> Result<(), String> {
    let (mode, args) = match cli.command {
        Commands::Build(a) => (Mode::Build, a),
        Commands::Size(a) => (Mode::Size, a),
        Commands::New(a) => {
            let (dir, name) = init::scaffold_project(
                &a.path,
                a.name.as_deref(),
                init::ScaffoldMode::New,
                a.no_git,
            )?;
            println!(
                "Created hubris-monolith project `{name}` in {}",
                dir.display()
            );
            println!("Next steps:");
            println!("  cd {}", dir.display());
            println!("  # Edit chip.toml, src/lib.rs, and src/tasks/ for your board");
            println!("  cargo hubris-monolith build");
            return Ok(());
        }
        Commands::Init(a) => {
            let (dir, name) = init::scaffold_project(
                &a.path,
                a.name.as_deref(),
                init::ScaffoldMode::Init,
                a.no_git,
            )?;
            println!(
                "Initialized hubris-monolith project `{name}` in {}",
                dir.display()
            );
            println!("Next steps:");
            println!("  # Edit chip.toml, src/lib.rs, and src/tasks/ for your board");
            println!("  cargo hubris-monolith build");
            return Ok(());
        }
    };

    let manifest_path = args
        .manifest_path
        .canonicalize()
        .map_err(|e| format!("manifest not found ({}): {e}", args.manifest_path.display()))?;
    let project_dir = manifest_path.parent().unwrap();
    let hubris_toml_path = args
        .hubris_toml
        .unwrap_or_else(|| project_dir.join("Hubris.toml"));
    let hubris_toml_dir = hubris_toml_path.parent().unwrap_or(project_dir);

    let mut cfg = HubrisConfig::load(&hubris_toml_path)?;
    if let Some(hp) = args.hubris_path {
        cfg.kernel.hubris_path = Some(hp);
    }
    cfg.validate_kernel_source()?;
    let chip = ChipConfig::load(&cfg.chip, hubris_toml_dir)?;

    let build_dir = project_dir
        .join("target/hubris-monolith")
        .join(&cfg.name)
        .join(&args.profile);
    std::fs::create_dir_all(&build_dir)
        .map_err(|e| format!("failed to create {}: {e}", build_dir.display()))?;

    let toolchain = args.toolchain.as_deref();
    let (sysroot, tools_bin) = find_llvm_tools(toolchain, project_dir)?;

    // Stage 1: Build userspace single-binary object in-process via `cargo-megabin`
    let userspace_obj = build_dir.join("userspace.o");
    let mut megabin_opts = cargo_megabin::BuildOptions::cargo(&chip.target, &userspace_obj);
    megabin_opts.toolchain = args.toolchain.clone();
    megabin_opts.manifest_path = Some(manifest_path.clone());
    megabin_opts.profile = args.profile.clone();
    megabin_opts.cpu = Some(chip.cpu.clone());
    megabin_opts.offline = args.offline;
    megabin_opts.shared_patterns = cfg.shared_statics.clone();

    let megabin_report = cargo_megabin::build(&megabin_opts)?;
    cargo_megabin::print_report(&megabin_report, &userspace_obj, false);

    // Stage 2: Extract `.hubris.tasks` + `.megabin.meta`
    let meta = elf_meta::extract_userspace_meta(&userspace_obj)?;

    // Stage 3a (Pass 1): Link userspace at a temporary base to measure exact RX Flash size
    let probe_u_layout = layout::plan_layout(
        &cfg,
        &chip,
        &meta,
        32,
        32,
        chip.flash.size.saturating_sub(64),
    )?;
    let probe_u_elf = link_userspace(
        &tools_bin,
        &sysroot,
        &chip,
        &probe_u_layout,
        &userspace_obj,
        &build_dir,
    )?;
    let (u_min, u_max) = elf_merge::elf_flash_bounds(&probe_u_elf)?;
    let u_flash_size = mpu_align_size(chip.mpu, (u_max - u_min).max(32));

    // Stage 3-5: Build kernel & link userspace at final addresses.
    // Fast path (1 kernel compile): if both `[kernel].flash` & `[kernel].ram` are pinned,
    // or if we have a cached kernel size from a previous build, link userspace directly
    // at those bounds and build the kernel once. Fall back to a 2-pass probe only on a
    // clean auto-sized build or if the kernel grew past / shrank significantly from the cache.
    let hubris_cache = kernel_build::default_hubris_cache_dir();
    let hubris_dir = kernel_build::ensure_hubris_checkout(&cfg, &hubris_cache, args.offline)?;

    let k_stack_needed = cfg
        .kernel
        .stack
        .max(meta.kernel_init_statics_bytes as u32 + 512);
    let size_cache_path = build_dir.join("kernel-size-cache.json");
    let cached_size = KernelSizeCache::load(&size_cache_path);
    let both_pinned = cfg.kernel.flash.is_some() && cfg.kernel.ram.is_some();

    let single_pass_bounds: Option<(u32, u32)> = if both_pinned {
        Some((cfg.kernel.flash.unwrap(), cfg.kernel.ram.unwrap()))
    } else {
        cached_size.map(|c| {
            let kf = cfg.kernel.flash.unwrap_or(c.flash_reserved);
            let kr = cfg.kernel.ram.unwrap_or_else(|| {
                c.ram_reserved
                    .max(align_up_u32(c.ram_used + k_stack_needed, 32))
            });
            (kf, kr)
        })
    };

    let link_final_userspace =
        |kf: u32,
         kr: u32|
         -> Result<(PlannedLayout, PathBuf, MemRange, BTreeMap<String, u32>), String> {
            let lay = layout::plan_layout(&cfg, &chip, &meta, kf, kr, u_flash_size)?;
            let u_elf = link_userspace(
                &tools_bin,
                &sysroot,
                &chip,
                &lay,
                &userspace_obj,
                &build_dir,
            )?;
            let (umin, umax) = elf_merge::elf_flash_bounds(&u_elf)?;
            let actual_u = MemRange {
                base: lay.userspace_flash.base,
                size: mpu_align_size(chip.mpu, (umax - umin).max(32)),
            };
            if actual_u.size > lay.userspace_flash.size {
                return Err(format!(
                    "final userspace flash ({} B) exceeded planned {} B",
                    actual_u.size, lay.userspace_flash.size
                ));
            }
            let addrs = elf_meta::read_elf_symbols(&u_elf)?;
            Ok((lay, u_elf, actual_u, addrs))
        };

    // Try single-pass build when we have pinned or cached kernel bounds.
    let mut single_pass_result: Option<(PlannedLayout, PathBuf, MemRange, PathBuf, u32, u32)> =
        None;
    let mut measured_shrink: Option<(u32, u32)> = None;
    if let Some((cand_kf, cand_kr)) = single_pass_bounds {
        if let Ok((lay, u_elf, actual_u, addrs)) = link_final_userspace(cand_kf, cand_kr) {
            if mode == Mode::Size && both_pinned {
                print_size_table(&cfg, &chip, &lay, actual_u);
                return Ok(());
            }
            match kernel_build::build_kernel_elf(
                &cfg,
                &chip,
                &lay,
                actual_u,
                &addrs,
                &hubris_dir,
                &build_dir,
                &args.profile,
                toolchain,
                args.offline,
            ) {
                Ok(k_elf) => {
                    let (kf_used, kr_used) = elf_merge::elf_memory_used(
                        &k_elf,
                        chip.flash.base,
                        chip.flash.size,
                        chip.ram.base,
                        chip.ram.size,
                    )?;
                    let flash_too_loose =
                        cfg.kernel.flash.is_none() && cand_kf > align_up_u32(kf_used + 256, 32);
                    let ram_too_loose = cfg.kernel.ram.is_none()
                        && cand_kr > align_up_u32(kr_used + k_stack_needed + 64, 32);
                    if !flash_too_loose && !ram_too_loose {
                        KernelSizeCache {
                            flash_used: kf_used,
                            ram_used: kr_used,
                            flash_reserved: cand_kf,
                            ram_reserved: cand_kr,
                        }
                        .save(&size_cache_path);
                        single_pass_result = Some((lay, u_elf, actual_u, k_elf, kf_used, kr_used));
                    } else {
                        println!(
                            "hubris-monolith: kernel shrank ({kf_used} B flash, {kr_used} B ram); tightening layout..."
                        );
                        measured_shrink = Some((kf_used, kr_used));
                    }
                }
                Err(e) if both_pinned => return Err(e),
                Err(_) => {
                    println!(
                        "hubris-monolith: cached kernel bounds ({cand_kf} B flash, {cand_kr} B ram) insufficient; re-probing kernel size..."
                    );
                }
            }
        } else if both_pinned {
            // Re-run to return the concrete layout error when bounds were explicitly pinned.
            link_final_userspace(cand_kf, cand_kr)?;
        }
    }

    let (layout, userspace_elf, actual_u_flash, kernel_elf, k_flash_used, k_ram_used) =
        if let Some(res) = single_pass_result {
            res
        } else {
            // Either use the just-measured shrunk sizes directly, or probe with generous bounds.
            let (k_flash_used, k_ram_used) = if let Some(measured) = measured_shrink {
                measured
            } else {
                let k_probe_flash = cfg
                    .kernel
                    .flash
                    .unwrap_or_else(|| chip.flash.size.saturating_sub(u_flash_size + 4096));
                let k_probe_ram = cfg
                    .kernel
                    .ram
                    .unwrap_or_else(|| (chip.ram.size / 2).max(k_stack_needed + 4096));

                let probe_k_layout = layout::plan_layout(
                    &cfg,
                    &chip,
                    &meta,
                    k_probe_flash,
                    k_probe_ram,
                    u_flash_size,
                )?;
                let mut probe_entries = BTreeMap::new();
                probe_entries.insert(
                    probe_k_layout.kernel_init_symbol.clone(),
                    probe_k_layout.userspace_flash.base + 0x123,
                );
                for t in &probe_k_layout.tasks {
                    probe_entries
                        .insert(t.symbol.clone(), probe_k_layout.userspace_flash.base + 0x10);
                }

                let probe_k_elf = kernel_build::build_kernel_elf(
                    &cfg,
                    &chip,
                    &probe_k_layout,
                    probe_k_layout.userspace_flash,
                    &probe_entries,
                    &hubris_dir,
                    &build_dir,
                    &args.profile,
                    toolchain,
                    args.offline,
                )?;
                elf_merge::elf_memory_used(
                    &probe_k_elf,
                    chip.flash.base,
                    chip.flash.size,
                    chip.ram.base,
                    chip.ram.size,
                )?
            };

            let k_flash_min = align_up_u32(k_flash_used + 64, 32);
            let k_ram_min = align_up_u32(k_ram_used + k_stack_needed, 32);

            let final_k_flash = match cfg.kernel.flash {
                Some(cap) => {
                    if k_flash_min > cap {
                        return Err(format!(
                            "kernel flash ({k_flash_used} B) exceeds configured `[kernel].flash = {cap}`"
                        ));
                    }
                    cap
                }
                None => k_flash_min,
            };
            let final_k_ram = match cfg.kernel.ram {
                Some(cap) => {
                    if k_ram_min > cap {
                        return Err(format!(
                            "kernel RAM ({k_ram_used} B data/bss + {k_stack_needed} B stack = {k_ram_min} B) exceeds configured `[kernel].ram = {cap}`"
                        ));
                    }
                    cap
                }
                None => k_ram_min,
            };

            KernelSizeCache {
                flash_used: k_flash_used,
                ram_used: k_ram_used,
                flash_reserved: final_k_flash,
                ram_reserved: final_k_ram,
            }
            .save(&size_cache_path);

            let (lay, u_elf, actual_u, addrs) = link_final_userspace(final_k_flash, final_k_ram)?;
            if mode == Mode::Size {
                print_size_table(&cfg, &chip, &lay, actual_u);
                println!(
                    "  KERNEL ACTUAL: flash used = {} B / {} B, ram data/bss = {} B + stack = {} B / {} B",
                    k_flash_used, final_k_flash, k_ram_used, k_stack_needed, final_k_ram
                );
                return Ok(());
            }

            let k_elf = kernel_build::build_kernel_elf(
                &cfg,
                &chip,
                &lay,
                actual_u,
                &addrs,
                &hubris_dir,
                &build_dir,
                &args.profile,
                toolchain,
                args.offline,
            )?;
            let (final_kf_used, final_kr_used) = elf_merge::elf_memory_used(
                &k_elf,
                chip.flash.base,
                chip.flash.size,
                chip.ram.base,
                chip.ram.size,
            )?;
            KernelSizeCache {
                flash_used: final_kf_used,
                ram_used: final_kr_used,
                flash_reserved: final_k_flash,
                ram_reserved: final_k_ram,
            }
            .save(&size_cache_path);

            (lay, u_elf, actual_u, k_elf, final_kf_used, final_kr_used)
        };

    print_size_table(&cfg, &chip, &layout, actual_u_flash);
    println!(
        "  KERNEL ACTUAL: flash used = {} B / {} B, ram data/bss = {} B + stack = {} B / {} B",
        k_flash_used, layout.kernel_flash.size, k_ram_used, k_stack_needed, layout.kernel_ram.size
    );
    if mode == Mode::Size {
        return Ok(());
    }

    // Stage 6: Merge kernel.elf + userspace.elf -> firmware.elf
    let final_elf = args
        .output
        .unwrap_or_else(|| build_dir.join(format!("{}.elf", cfg.name)));
    elf_merge::merge_elfs(&kernel_elf, &userspace_elf, &final_elf)?;
    println!("hubris-monolith: wrote {}", final_elf.display());

    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}
