use std::path::{Path, PathBuf};
use std::process::Command;

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn hubris_monolith_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_cargo-hubris-monolith"))
}

#[test]
fn build_hello_example() {
    let root = workspace_root();
    let manifest = root.join("examples/hello/Cargo.toml");
    let out_elf = root.join("examples/hello/target/hubris-monolith/hello/release/hello.elf");

    let out = Command::new(hubris_monolith_bin())
        .env("HUBRIS_MONOLITH_NO_UPDATE_CHECK", "1")
        .args(["build", "--manifest-path", manifest.to_str().unwrap()])
        .output()
        .expect("failed to invoke cargo-hubris-monolith");

    assert!(
        out.status.success(),
        "building examples/hello failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert!(out_elf.exists(), "expected ELF at {}", out_elf.display());
}

#[test]
fn new_scaffold_project_builds_end_to_end() {
    let root = workspace_root();
    let tmp = std::env::temp_dir().join(format!(
        "hubris-monolith-scaffold-e2e-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();

    let proj_dir = tmp.join("scaffold-app");
    let new_out = Command::new(hubris_monolith_bin())
        .env("HUBRIS_MONOLITH_NO_UPDATE_CHECK", "1")
        .args(["new", proj_dir.to_str().unwrap(), "--no-git"])
        .output()
        .expect("failed to invoke cargo-hubris-monolith new");
    assert!(
        new_out.status.success(),
        "cargo-hubris-monolith new failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&new_out.stdout),
        String::from_utf8_lossy(&new_out.stderr),
    );

    // Point `hubris-monolith` at the local workspace crate until 0.1.0 is published
    let cargo_toml_path = proj_dir.join("Cargo.toml");
    let cargo_toml = std::fs::read_to_string(&cargo_toml_path).unwrap();
    let local_dep = format!(
        "hubris-monolith = {{ path = {:?} }}",
        root.join("crates/hubris-monolith")
    );
    assert!(cargo_toml.contains("hubris-monolith = \"0.1.0\""));
    std::fs::write(
        &cargo_toml_path,
        cargo_toml.replace("hubris-monolith = \"0.1.0\"", &local_dep),
    )
    .unwrap();

    let build = Command::new(hubris_monolith_bin())
        .env("HUBRIS_MONOLITH_NO_UPDATE_CHECK", "1")
        .args(["build", "--manifest-path", cargo_toml_path.to_str().unwrap()])
        .output()
        .expect("failed to invoke cargo-hubris-monolith build");
    assert!(
        build.status.success(),
        "building scaffolded project failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr),
    );

    let out_elf = proj_dir.join("target/hubris-monolith/scaffold-app/release/scaffold-app.elf");
    assert!(out_elf.exists(), "expected ELF at {}", out_elf.display());

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn qemu_ping_pong_boots_and_passes() {
    let root = workspace_root();
    let manifest = root.join("examples/qemu-ping-pong/Cargo.toml");
    let out_elf = root.join(
        "examples/qemu-ping-pong/target/hubris-monolith/qemu-ping-pong/release/qemu-ping-pong.elf",
    );

    let build = Command::new(hubris_monolith_bin())
        .env("HUBRIS_MONOLITH_NO_UPDATE_CHECK", "1")
        .args(["build", "--manifest-path", manifest.to_str().unwrap()])
        .output()
        .expect("failed to invoke cargo-hubris-monolith");

    assert!(
        build.status.success(),
        "building examples/qemu-ping-pong failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr),
    );
    assert!(out_elf.exists(), "expected ELF at {}", out_elf.display());

    let qemu = Command::new("qemu-system-arm")
        .args([
            "-machine",
            "mps2-an505",
            "-cpu",
            "cortex-m33",
            "-nographic",
            "-monitor",
            "none",
            "-semihosting-config",
            "enable=on,target=native,userspace=on",
            "-kernel",
            out_elf.to_str().unwrap(),
        ])
        .output()
        .expect("failed to spawn qemu-system-arm");

    let stdout = String::from_utf8_lossy(&qemu.stdout);
    let stderr = String::from_utf8_lossy(&qemu.stderr);
    let combined = format!("{stdout}{stderr}");
    assert!(
        qemu.status.success(),
        "QEMU exited with {}:\nstdout:\n{stdout}\nstderr:\n{stderr}",
        qemu.status,
    );
    for expected in [
        "[PASS] kernel_init executed in privileged mode",
        "[PASS] 5x Hubris sys_send/sys_recv_open/sys_reply IPC + isolated statics",
        "[PASS] cross-task generated notifications + supervisor task #0",
        "[PASS] Hubris SysTick timer + idle task preemption/wakeup",
        "=== ALL HUBRIS-MONOLITH QEMU TESTS PASSED ===",
    ] {
        assert!(
            combined.contains(expected),
            "missing expected output `{expected}` in QEMU output:\n{combined}"
        );
    }
}
