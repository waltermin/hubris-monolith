//! Deserializes `Hubris.toml` and `chip.toml` using `serde` + `toml`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MpuKind {
    Armv8M,
    Armv7M,
    Armv6M,
}

impl MpuKind {
    pub fn from_target(target: &str) -> Result<Self, String> {
        if target.starts_with("thumbv8m.") {
            Ok(MpuKind::Armv8M)
        } else if target.starts_with("thumbv7m-") || target.starts_with("thumbv7em-") {
            Ok(MpuKind::Armv7M)
        } else if target.starts_with("thumbv6m-") {
            Ok(MpuKind::Armv6M)
        } else {
            Err(format!(
                "unsupported ARM Cortex-M target `{target}`: expected `thumbv6m-*`, `thumbv7m-*`, `thumbv7em-*`, `thumbv8m.base-*`, or `thumbv8m.main-*`"
            ))
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize)]
pub struct MemRange {
    pub base: u32,
    pub size: u32,
}

#[derive(Debug, Clone, Deserialize)]
struct ChipMemory {
    flash: MemRange,
    ram: MemRange,
}

#[derive(Debug, Clone, Deserialize)]
struct RawChipConfig {
    name: String,
    target: String,
    cpu: String,
    irqs: u32,
    memory: ChipMemory,
    #[serde(default)]
    peripherals: BTreeMap<String, MemRange>,
    #[serde(default)]
    interrupts: BTreeMap<String, u32>,
}

#[derive(Debug, Clone)]
pub struct ChipConfig {
    pub name: String,
    pub target: String,
    pub cpu: String,
    pub mpu: MpuKind,
    pub irqs: u32,
    pub flash: MemRange,
    pub ram: MemRange,
    pub peripherals: BTreeMap<String, MemRange>,
    pub interrupts: BTreeMap<String, u32>,
}

fn default_hubris_git() -> String {
    "https://github.com/oxidecomputer/hubris.git".to_string()
}

fn default_min_stack() -> u64 {
    256
}

#[derive(Debug, Clone, Deserialize)]
pub struct KernelBuildConfig {
    #[serde(default = "default_hubris_git")]
    pub hubris_git: String,
    #[serde(default)]
    pub hubris_rev: Option<String>,
    #[serde(default)]
    pub hubris_path: Option<PathBuf>,
    pub stack: u32,
    /// Optional fixed Flash reservation/cap for the kernel (auto-sized if omitted).
    #[serde(default)]
    pub flash: Option<u32>,
    /// Optional fixed RAM reservation/cap for the kernel (auto-sized if omitted).
    #[serde(default)]
    pub ram: Option<u32>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct HubrisConfig {
    pub name: String,
    pub chip: String,
    #[serde(default = "default_min_stack")]
    pub min_stack: u64,
    #[serde(default)]
    pub shared_statics: Vec<String>,
    pub kernel: KernelBuildConfig,
}

/// Validates that `rev` is a full 40-character hexadecimal git commit SHA.
pub fn validate_git_rev(rev: &str) -> Result<String, String> {
    let trimmed = rev.trim();
    if trimmed.len() == 40 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(trimmed.to_ascii_lowercase())
    } else {
        Err(format!(
            "[kernel].hubris_rev `{trimmed}` must be a full 40-character hexadecimal git commit SHA (short hashes, branches, and tags are not allowed)"
        ))
    }
}

impl HubrisConfig {
    pub fn load(path: &Path) -> Result<Self, String> {
        let src = std::fs::read_to_string(path)
            .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        let mut cfg: Self = toml::from_str(&src)
            .map_err(|e| format!("failed to parse {}: {e}", path.display()))?;
        if let Some(ref rev) = cfg.kernel.hubris_rev {
            cfg.kernel.hubris_rev = Some(validate_git_rev(rev)?);
        }
        let base_dir = path.parent().unwrap_or(Path::new("."));
        if let Some(ref p) = cfg.kernel.hubris_path {
            if !p.is_absolute() {
                cfg.kernel.hubris_path = Some(base_dir.join(p));
            }
        }
        Ok(cfg)
    }

    /// Enforce that a git-sourced kernel always pins an exact 40-char commit SHA.
    pub fn validate_kernel_source(&self) -> Result<(), String> {
        if self.kernel.hubris_path.is_some() {
            return Ok(());
        }
        match self.kernel.hubris_rev.as_deref() {
            Some(rev) => {
                validate_git_rev(rev)?;
                Ok(())
            }
            None => Err(
                "missing required `[kernel].hubris_rev` in Hubris.toml: \
                 the Hubris kernel must be pinned to a full 40-character hexadecimal git commit SHA \
                 (or pass `--hubris-path` for a local checkout)"
                    .into(),
            ),
        }
    }
}

impl ChipConfig {
    pub fn load(spec: &str, base_dir: &Path) -> Result<Self, String> {
        let p = Path::new(spec);
        let full = if p.is_absolute() {
            p.to_path_buf()
        } else {
            base_dir.join(p)
        };
        let contents = std::fs::read_to_string(&full)
            .map_err(|e| format!("failed to read chip definition {}: {e}", full.display()))?;
        let raw: RawChipConfig = toml::from_str(&contents)
            .map_err(|e| format!("failed to parse {}: {e}", full.display()))?;
        let mpu = MpuKind::from_target(&raw.target)?;
        Ok(Self {
            name: raw.name,
            target: raw.target,
            cpu: raw.cpu,
            mpu,
            irqs: raw.irqs,
            flash: raw.memory.flash,
            ram: raw.memory.ram,
            peripherals: raw.peripherals,
            interrupts: raw.interrupts,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_cfg(toml_str: &str) -> Result<HubrisConfig, String> {
        let mut cfg: HubrisConfig = toml::from_str(toml_str).map_err(|e| e.to_string())?;
        if let Some(ref rev) = cfg.kernel.hubris_rev {
            cfg.kernel.hubris_rev = Some(validate_git_rev(rev)?);
        }
        cfg.validate_kernel_source()?;
        Ok(cfg)
    }

    #[test]
    fn rejects_missing_hubris_rev() {
        let err = parse_cfg(
            r#"
            name = "app"
            chip = "chip.toml"
            [kernel]
            stack = 2048
            "#,
        )
        .unwrap_err();
        assert!(err.contains("hubris_rev"), "unexpected error: {err}");
    }

    #[test]
    fn rejects_short_hash_branch_tag_or_bad_length() {
        for bad in [
            "",
            "main",
            "HEAD",
            "v1.0.0",
            "bbc8ffc",                                  // 7 chars (short hash not allowed)
            "bbc8ffc19204",                             // 12 chars (short hash not allowed)
            "bbc8ffc19204b000065845e725244f6d672560dca", // 41 chars (too long)
            "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz", // non-hex
        ] {
            let err = parse_cfg(&format!(
                r#"
                name = "app"
                chip = "chip.toml"
                [kernel]
                hubris_rev = "{bad}"
                stack = 2048
                "#
            ))
            .unwrap_err();
            assert!(err.contains("40-character"), "failed for `{bad}`: {err}");
        }
    }

    #[test]
    fn accepts_full_40_char_sha_and_normalizes_lowercase() {
        let cfg = parse_cfg(
            r#"
            name = "app"
            chip = "chip.toml"
            [kernel]
            hubris_rev = "BBC8FFC19204B000065845E725244F6D672560DC"
            stack = 2048
            "#,
        )
        .unwrap();
        assert_eq!(
            cfg.kernel.hubris_rev.as_deref(),
            Some("bbc8ffc19204b000065845e725244f6d672560dc")
        );
    }

    #[test]
    fn allows_local_hubris_path_without_rev() {
        let cfg = parse_cfg(
            r#"
            name = "app"
            chip = "chip.toml"
            [kernel]
            hubris_path = "/tmp/local-hubris"
            stack = 2048
            "#,
        )
        .unwrap();
        assert!(cfg.kernel.hubris_rev.is_none());
        assert_eq!(
            cfg.kernel.hubris_path,
            Some(PathBuf::from("/tmp/local-hubris"))
        );
    }

    #[test]
    fn infers_mpu_from_target_triple() {
        assert_eq!(
            MpuKind::from_target("thumbv6m-none-eabi").unwrap(),
            MpuKind::Armv6M
        );
        assert_eq!(
            MpuKind::from_target("thumbv7m-none-eabi").unwrap(),
            MpuKind::Armv7M
        );
        assert_eq!(
            MpuKind::from_target("thumbv7em-none-eabihf").unwrap(),
            MpuKind::Armv7M
        );
        assert_eq!(
            MpuKind::from_target("thumbv8m.base-none-eabi").unwrap(),
            MpuKind::Armv8M
        );
        assert_eq!(
            MpuKind::from_target("thumbv8m.main-none-eabihf").unwrap(),
            MpuKind::Armv8M
        );
        assert!(MpuKind::from_target("riscv32imac-unknown-none-elf").is_err());
    }
}
