//! `tsi self-uninstall` and `tsi bootstrap` against a throwaway prefix.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

fn tsi(prefix: &Path, args: &[&str], stdin: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_tsi"))
        .args(args)
        .args(["--prefix", prefix.to_str().unwrap()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // A command that never prompts may have exited already; that is fine.
    let _ = child.stdin.take().unwrap().write_all(stdin.as_bytes());
    child.wait_with_output().unwrap()
}

fn combined(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

fn fake_install(prefix: &Path) {
    std::fs::create_dir_all(prefix.join("bin")).unwrap();
    std::fs::write(prefix.join("bin/tsi"), "").unwrap();
}

#[test]
fn self_uninstall_deletes_only_after_a_yes() {
    let temp = tempfile::tempdir().unwrap();
    let prefix = temp.path().join("prefix");
    fake_install(&prefix);

    for answer in ["n\n", "\n"] {
        let out = tsi(&prefix, &["self-uninstall"], answer);
        assert!(out.status.success(), "{}", combined(&out));
        assert!(prefix.join("bin/tsi").exists(), "answer {answer:?}");
    }

    let out = tsi(&prefix, &["self-uninstall"], "y\n");
    assert!(out.status.success(), "{}", combined(&out));
    assert!(!prefix.exists());
}

#[test]
fn self_uninstall_refuses_a_directory_that_is_not_a_tsi_install() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(temp.path().join("notes.txt"), "keep").unwrap();

    let out = tsi(temp.path(), &["self-uninstall", "--yes"], "");
    assert!(!out.status.success(), "{}", combined(&out));
    assert!(temp.path().join("notes.txt").exists());

    let out = tsi(
        &temp.path().join("missing"),
        &["self-uninstall", "--yes"],
        "",
    );
    assert!(!out.status.success(), "{}", combined(&out));
}

/// `remove` used to delete TSI. A script or habit from then must not delete anything.
#[test]
fn remove_is_about_packages_and_never_deletes_tsi() {
    let temp = tempfile::tempdir().unwrap();
    let prefix = temp.path().join("prefix");
    fake_install(&prefix);

    for args in [&["remove"][..], &["remove", "--yes"]] {
        let out = tsi(&prefix, args, "y\n");
        assert!(!out.status.success(), "{}", combined(&out));
        assert!(prefix.join("bin/tsi").exists());
    }
    let out = tsi(&prefix, &["remove"], "");
    assert!(
        combined(&out).contains("self-uninstall"),
        "{}",
        combined(&out)
    );

    let out = tsi(&prefix, &["remove", "zlib"], "");
    assert!(
        combined(&out).contains("zlib was not installed"),
        "{}",
        combined(&out)
    );
}

#[test]
fn bootstrap_without_package_definitions_fails() {
    let temp = tempfile::tempdir().unwrap();
    let out = tsi(temp.path(), &["bootstrap"], "");
    assert!(!out.status.success());
    assert!(combined(&out).contains("tsi update"), "{}", combined(&out));
}

#[cfg(unix)]
#[test]
fn bootstrap_installs_the_whole_toolchain_once() {
    let temp = tempfile::tempdir().unwrap();
    let (defs, src) = (temp.path().join("defs"), temp.path().join("src"));
    let prefix = temp.path().join("prefix");
    std::fs::create_dir_all(&defs).unwrap();
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("README"), "fixture").unwrap();
    for name in tsi::core::bootstrap::BOOTSTRAP_PACKAGES {
        let body = serde_json::json!({
            "name": name,
            "version": "1.0",
            "source": { "type": "local", "path": src },
            "build_system": "custom",
            "build_commands": ["mkdir -p \"$TSI_INSTALL_DIR/share\"", "touch \"$TSI_INSTALL_DIR/share/x\""],
        });
        std::fs::write(defs.join(format!("{name}.json")), body.to_string()).unwrap();
    }
    let out = tsi(&prefix, &["update", "--local", defs.to_str().unwrap()], "");
    assert!(out.status.success(), "{}", combined(&out));

    let out = tsi(&prefix, &["bootstrap"], "");
    assert!(out.status.success(), "{}", combined(&out));
    let db = tsi::core::database::Database::new(&prefix.join("db")).unwrap();
    assert!(tsi::core::bootstrap::is_bootstrap_complete(&db));

    let out = tsi(&prefix, &["bootstrap"], "");
    assert!(
        combined(&out).contains("already complete"),
        "{}",
        combined(&out)
    );
}
