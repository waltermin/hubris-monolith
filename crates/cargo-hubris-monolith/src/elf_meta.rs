//! Extracts `.hubris.tasks` and `.megabin.meta` metadata from `userspace.o`
//! and reads linked symbol addresses from `userspace.elf` directly in-process
//! via the `object` crate + `serde_json`.

use std::collections::BTreeMap;
use std::path::Path;

use object::{Object, ObjectSection, ObjectSymbol};
use serde::Deserialize;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskPriority {
    Numeric(u8),
    Idle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RamMode {
    Stack,
    #[serde(rename = "ram")]
    TotalRam,
}

#[derive(Debug, Clone, Deserialize)]
pub struct IrqBinding {
    #[serde(rename = "irq")]
    pub irq_name: String,
    pub mask: u32,
}

#[derive(Debug, Clone)]
pub struct TaskDecl {
    pub name: String,
    pub symbol: String,
    pub priority: TaskPriority,
    pub ram_mode: RamMode,
    pub ram_bytes: u64,
    pub start: bool,
    pub uses: Vec<String>,
    pub interrupts: Vec<IrqBinding>,
    pub statics_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct UserspaceMeta {
    pub tasks: Vec<TaskDecl>,
    pub kernel_init_symbols: Vec<String>,
    pub kernel_init_statics_bytes: u64,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawPriority {
    Numeric(u8),
    Str(String),
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum RawHubrisRecord {
    KernelInit {
        symbol: String,
    },
    Task {
        name: String,
        symbol: String,
        priority: RawPriority,
        ram_mode: RamMode,
        ram_bytes: u64,
        start: bool,
        #[serde(default)]
        uses: Vec<String>,
        #[serde(default)]
        interrupts: Vec<IrqBinding>,
    },
}

#[derive(Deserialize)]
struct MegabinMetaEntry {
    name: String,
    statics_bytes: u64,
}

#[derive(Deserialize)]
struct MegabinMeta {
    entrypoints: Vec<MegabinMetaEntry>,
}

fn read_section_str(file: &object::File<'_>, obj_path: &Path, name: &str) -> Result<String, String> {
    let sec = file
        .section_by_name(name)
        .ok_or_else(|| format!("missing `{name}` section in {}", obj_path.display()))?;
    let bytes = sec
        .data()
        .map_err(|e| format!("failed to read `{name}` data in {}: {e}", obj_path.display()))?;
    String::from_utf8(bytes.to_vec())
        .map_err(|e| format!("`{name}` section in {} is not valid UTF-8: {e}", obj_path.display()))
}

pub fn extract_userspace_meta(userspace_obj: &Path) -> Result<UserspaceMeta, String> {
    let bytes = std::fs::read(userspace_obj)
        .map_err(|e| format!("failed to read {}: {e}", userspace_obj.display()))?;
    let file = object::File::parse(&*bytes)
        .map_err(|e| format!("failed to parse ELF {}: {e}", userspace_obj.display()))?;

    let tasks_raw = read_section_str(&file, userspace_obj, ".hubris.tasks")?;
    let megabin_raw = read_section_str(&file, userspace_obj, ".megabin.meta")?;

    let megabin: MegabinMeta = serde_json::from_str(&megabin_raw)
        .map_err(|e| format!("failed to parse `.megabin.meta` JSON: {e}"))?;
    let statics_map: BTreeMap<String, u64> = megabin
        .entrypoints
        .into_iter()
        .map(|e| (e.name, e.statics_bytes))
        .collect();

    let mut tasks = Vec::new();
    let mut kernel_init_symbols = Vec::new();
    let mut kernel_init_statics_bytes = 0u64;

    for (idx, line) in tasks_raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let rec: RawHubrisRecord = serde_json::from_str(trimmed)
            .map_err(|e| format!("failed to parse `.hubris.tasks` line {}: {e}", idx + 1))?;
        match rec {
            RawHubrisRecord::KernelInit { symbol } => {
                kernel_init_statics_bytes = statics_map.get(&symbol).copied().unwrap_or(0);
                kernel_init_symbols.push(symbol);
            }
            RawHubrisRecord::Task {
                name,
                symbol,
                priority,
                ram_mode,
                ram_bytes,
                start,
                uses,
                interrupts,
            } => {
                let priority = match priority {
                    RawPriority::Numeric(p) => TaskPriority::Numeric(p),
                    RawPriority::Str(ref s) if s == "idle" => TaskPriority::Idle,
                    RawPriority::Str(s) => {
                        return Err(format!("invalid priority `{s}` for task `{name}`"));
                    }
                };
                let statics_bytes = *statics_map.get(&symbol).ok_or_else(|| {
                    format!("task `{name}` entrypoint `{symbol}` not found in `.megabin.meta`")
                })?;
                tasks.push(TaskDecl {
                    name,
                    symbol,
                    priority,
                    ram_mode,
                    ram_bytes,
                    start,
                    uses,
                    interrupts,
                    statics_bytes,
                });
            }
        }
    }

    Ok(UserspaceMeta {
        tasks,
        kernel_init_symbols,
        kernel_init_statics_bytes,
    })
}

pub fn read_elf_symbols(elf_path: &Path) -> Result<BTreeMap<String, u32>, String> {
    let bytes = std::fs::read(elf_path)
        .map_err(|e| format!("failed to read {}: {e}", elf_path.display()))?;
    let file = object::File::parse(&*bytes)
        .map_err(|e| format!("failed to parse ELF {}: {e}", elf_path.display()))?;

    let mut map = BTreeMap::new();
    for sym in file.symbols() {
        if sym.is_definition() {
            if let Ok(name) = sym.name() {
                if !name.is_empty() {
                    map.insert(name.to_string(), sym.address() as u32);
                }
            }
        }
    }
    Ok(map)
}
