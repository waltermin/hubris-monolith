//! Project scaffolding for `cargo hubris-monolith new` and `init`.

use std::path::{Path, PathBuf};
use std::process::Command;

const TMPL_CARGO_TOML: &str = include_str!("../templates/init/Cargo.toml.tmpl");
const TMPL_HUBRIS_TOML: &str = include_str!("../templates/init/Hubris.toml.tmpl");
const TMPL_CHIP_TOML: &str = include_str!("../templates/init/chip.toml");
const TMPL_CARGO_CONFIG: &str = include_str!("../templates/init/cargo_config.toml");
const TMPL_RUST_TOOLCHAIN: &str = include_str!("../templates/init/rust-toolchain.toml");
const TMPL_GITIGNORE: &str = include_str!("../templates/init/gitignore");
const TMPL_LIB_RS: &str = include_str!("../templates/init/src/lib.rs");
const TMPL_TASKS_MOD_RS: &str = include_str!("../templates/init/src/tasks/mod.rs");
const TMPL_SUPERVISOR_RS: &str = include_str!("../templates/init/src/tasks/supervisor.rs");
const TMPL_IDLE_RS: &str = include_str!("../templates/init/src/tasks/idle.rs");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScaffoldMode {
    /// `new <path>`: destination must not already exist.
    New,
    /// `init [path]`: initializes in an existing (or newly created) directory
    /// without overwriting existing project files.
    Init,
}

fn validate_project_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("project name cannot be empty".into());
    }
    let first = name.chars().next().unwrap();
    if !(first.is_ascii_alphabetic() || first == '_') {
        return Err(format!(
            "invalid project name `{name}`: must start with an ASCII letter or `_` (override with `--name`)"
        ));
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(format!(
            "invalid project name `{name}`: only ASCII letters, digits, `-`, and `_` are allowed (override with `--name`)"
        ));
    }
    Ok(())
}

fn derive_project_name(dir: &Path, explicit: Option<&str>) -> Result<String, String> {
    let name = match explicit {
        Some(n) => n.to_string(),
        None => {
            let abs = std::path::absolute(dir)
                .map_err(|e| format!("failed to resolve path {}: {e}", dir.display()))?;
            abs.file_name()
                .and_then(|s| s.to_str())
                .ok_or_else(|| {
                    format!(
                        "could not determine project name from `{}`; pass `--name <NAME>`",
                        dir.display()
                    )
                })?
                .to_string()
        }
    };
    validate_project_name(&name)?;
    Ok(name)
}

fn is_inside_git_repo(dir: &Path) -> bool {
    let mut cur = Some(dir);
    while let Some(p) = cur {
        if p.join(".git").exists() {
            return true;
        }
        cur = p.parent();
    }
    false
}

/// Scaffolds a new `hubris-monolith` project at `dir`.
pub fn scaffold_project(
    dir: &Path,
    name_override: Option<&str>,
    mode: ScaffoldMode,
    no_git: bool,
) -> Result<(PathBuf, String), String> {
    if mode == ScaffoldMode::New && dir.exists() {
        return Err(format!(
            "destination `{}` already exists; use `init` to initialize an existing directory",
            dir.display()
        ));
    }

    let name = derive_project_name(dir, name_override)?;

    let files: [(&str, String); 10] = [
        ("Cargo.toml", TMPL_CARGO_TOML.replace("{{name}}", &name)),
        ("Hubris.toml", TMPL_HUBRIS_TOML.replace("{{name}}", &name)),
        ("chip.toml", TMPL_CHIP_TOML.to_string()),
        (".cargo/config.toml", TMPL_CARGO_CONFIG.to_string()),
        ("rust-toolchain.toml", TMPL_RUST_TOOLCHAIN.to_string()),
        (".gitignore", TMPL_GITIGNORE.to_string()),
        ("src/lib.rs", TMPL_LIB_RS.to_string()),
        ("src/tasks/mod.rs", TMPL_TASKS_MOD_RS.to_string()),
        ("src/tasks/supervisor.rs", TMPL_SUPERVISOR_RS.to_string()),
        ("src/tasks/idle.rs", TMPL_IDLE_RS.to_string()),
    ];

    // Check before writing anything so `init` never partially overwrites an existing project.
    if mode == ScaffoldMode::Init {
        for (rel, _) in &files {
            let full = dir.join(rel);
            if full.exists() {
                return Err(format!(
                    "refusing to overwrite existing file `{}`",
                    full.display()
                ));
            }
        }
    }

    std::fs::create_dir_all(dir)
        .map_err(|e| format!("failed to create directory {}: {e}", dir.display()))?;

    for (rel, contents) in &files {
        let full = dir.join(rel);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create directory {}: {e}", parent.display()))?;
        }
        std::fs::write(&full, contents)
            .map_err(|e| format!("failed to write {}: {e}", full.display()))?;
    }

    if !no_git && !is_inside_git_repo(dir) {
        let _ = Command::new("git").args(["init", "-q"]).current_dir(dir).status();
    }

    Ok((dir.to_path_buf(), name))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "hubris-monolith-init-test-{label}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&p);
        p
    }

    #[test]
    fn new_creates_project_and_substitutes_name() {
        let dir = temp_dir("new-app").join("my-firmware");
        let (out_dir, name) = scaffold_project(&dir, None, ScaffoldMode::New, true).unwrap();
        assert_eq!(out_dir, dir);
        assert_eq!(name, "my-firmware");

        let cargo_toml = std::fs::read_to_string(dir.join("Cargo.toml")).unwrap();
        assert!(cargo_toml.contains("name = \"my-firmware\""));
        let hubris_toml = std::fs::read_to_string(dir.join("Hubris.toml")).unwrap();
        assert!(hubris_toml.contains("name = \"my-firmware\""));

        for rel in [
            "chip.toml",
            ".cargo/config.toml",
            "rust-toolchain.toml",
            ".gitignore",
            "src/lib.rs",
            "src/tasks/mod.rs",
            "src/tasks/supervisor.rs",
            "src/tasks/idle.rs",
        ] {
            assert!(dir.join(rel).exists(), "missing scaffolded file {rel}");
        }

        // Calling `new` again on the same path must fail
        let err = scaffold_project(&dir, None, ScaffoldMode::New, true).unwrap_err();
        assert!(err.contains("already exists"), "unexpected error: {err}");

        let _ = std::fs::remove_dir_all(dir.parent().unwrap());
    }

    #[test]
    fn init_works_in_existing_dir_and_refuses_to_overwrite() {
        let dir = temp_dir("init-existing");
        std::fs::create_dir_all(&dir).unwrap();

        let (_, name) = scaffold_project(&dir, Some("custom_app"), ScaffoldMode::Init, true).unwrap();
        assert_eq!(name, "custom_app");
        assert!(dir.join("Cargo.toml").exists());

        // Second `init` refuses to overwrite existing files
        let err = scaffold_project(&dir, Some("custom_app"), ScaffoldMode::Init, true).unwrap_err();
        assert!(err.contains("refusing to overwrite"), "unexpected error: {err}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_invalid_project_names() {
        let dir = temp_dir("bad-name");
        for bad in ["", "123app", "bad name", "foo/bar"] {
            let err = scaffold_project(&dir, Some(bad), ScaffoldMode::New, true).unwrap_err();
            assert!(
                err.contains("invalid project name") || err.contains("cannot be empty"),
                "unexpected error for `{bad}`: {err}"
            );
        }
    }
}
