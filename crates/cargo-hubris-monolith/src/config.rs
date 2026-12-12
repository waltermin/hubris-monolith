//! Deserializes `Hubris.toml` and `chip.toml` using `serde` + `toml`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;

const BUILTIN_MPS2_AN505: &str = include_str!("../../../chips/mps2-an505.toml");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MpuKind {
    Armv8M,
    Armv7M,
    Armv6M,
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
    mpu: MpuKind,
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

pub fn validate_git_rev(rev: &str) -> Result<String, String> {
    let trimmed = rev.trim();
    if (7..=40).contains(&trimmed.len()) && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(trimmed.to_ascii_lowercase())
    } else {
        Err(format!(
            "[kernel].hubris_rev `{trimmed}` must be a pinned hexadecimal git commit hash of 7 to 40 characters (branches and tags are not allowed)"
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
                 the Hubris kernel must be pinned to a hexadecimal git commit hash (7-40 chars) \
                 (or pass `--hubris-path` for a local checkout)"
                    .into(),
            ),
        }
    }
}

impl ChipConfig {
    pub fn load(spec: &str, base_dir: &Path) -> Result<Self, String> {
        let (label, src) = match spec {
            "mps2-an505" => ("builtin mps2-an505.toml".to_string(), BUILTIN_MPS2_AN505.to_string()),
            other => {
                let p = Path::new(other);
                let full = if p.is_absolute() {
                    p.to_path_buf()
                } else {
                    base_dir.join(p)
                };
                let contents = std::fs::read_to_string(&full)
                    .map_err(|e| format!("failed to read chip definition {}: {e}", full.display()))?;
                (full.display().to_string(), contents)
            }
        };
        let raw: RawChipConfig = toml::from_str(&src)
            .map_err(|e| format!("failed to parse {label}: {e}"))?;
        Ok(Self {
            name: raw.name,
            target: raw.target,
            cpu: raw.cpu,
            mpu: raw.mpu,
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
            chip = "mps2-an505"
            [kernel]
            stack = 2048
            "#,
        )
        .unwrap_err();
        assert!(err.contains("hubris_rev"), "unexpected error: {err}");
    }

    #[test]
    fn rejects_unpinned_branch_tag_or_bad_length() {
        for bad in [
            "",
            "main",
            "HEAD",
            "v1.0.0",
            "bbc8ff", // 6 chars (too short)
            "bbc8ffc19204b000065845e725244f6d672560dca", // 41 chars (too long)
            "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz",
        ] {
            let err = parse_cfg(&format!(
                r#"
                name = "app"
                chip = "mps2-an505"
                [kernel]
                hubris_rev = "{bad}"
                stack = 2048
                "#
            ))
            .unwrap_err();
            assert!(err.contains("7 to 40"), "failed for `{bad}`: {err}");
        }
    }

    #[test]
    fn accepts_pinned_short_and_full_shas_and_normalizes_lowercase() {
        for (input, expected) in [
            ("BBC8FFC", "bbc8ffc"),
            ("bbc8ffc19204", "bbc8ffc19204"),
            (
                "BBC8FFC19204B000065845E725244F6D672560DC",
                "bbc8ffc19204b000065845e725244f6d672560dc",
            ),
        ] {
            let cfg = parse_cfg(&format!(
                r#"
                name = "app"
                chip = "mps2-an505"
                [kernel]
                hubris_rev = "{input}"
                stack = 2048
                "#
            ))
            .unwrap();
            assert_eq!(cfg.kernel.hubris_rev.as_deref(), Some(expected));
        }
    }

    #[test]
    fn allows_local_hubris_path_without_rev() {
        let cfg = parse_cfg(
            r#"
            name = "app"
            chip = "mps2-an505"
            [kernel]
            hubris_path = "/tmp/local-hubris"
            stack = 2048
            "#,
        )
        .unwrap();
        assert!(cfg.kernel.hubris_rev.is_none());
        assert_eq!(cfg.kernel.hubris_path, Some(PathBuf::from("/tmp/local-hubris")));
    }
}
