//! The `make` and `autotools` build paths, driven by a tiny local source tree.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

fn tsi(prefix: &Path, args: &[&str]) {
    let out = Command::new(env!("CARGO_BIN_EXE_tsi"))
        .args(args)
        .args(["--prefix", prefix.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

const MAKEFILE: &str = "all:\n\techo built > out\ninstall:\n\tmkdir -p $(PREFIX)/share\n\tcp out $(PREFIX)/share/out\n";

fn install_and_check(build_system: &str, files: &[(&str, &str)]) {
    let temp = tempfile::tempdir().unwrap();
    let (defs, src) = (temp.path().join("defs"), temp.path().join("src"));
    let prefix = temp.path().join("prefix");
    std::fs::create_dir_all(&defs).unwrap();
    std::fs::create_dir_all(&src).unwrap();
    for (name, body) in files {
        let path = src.join(name);
        std::fs::write(&path, body).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let body = serde_json::json!({
        "name": "foo",
        "version": "1.0",
        "source": { "type": "local", "path": src },
        "build_system": build_system,
    });
    std::fs::write(defs.join("foo.json"), body.to_string()).unwrap();
    tsi(&prefix, &["update", "--local", defs.to_str().unwrap()]);

    tsi(&prefix, &["install", "foo"]);

    let out = prefix.join("install/foo-1.0/share/out");
    assert_eq!(std::fs::read_to_string(out).unwrap(), "built\n");
}

#[test]
fn make_package_builds_and_installs() {
    install_and_check("make", &[("Makefile", MAKEFILE)]);
}

#[test]
fn autotools_package_is_configured_with_its_install_prefix() {
    // A stand-in `configure` that writes the Makefile for the given --prefix.
    let configure = "#!/bin/sh\nwhile [ $# -gt 0 ]; do [ \"$1\" = --prefix ] && p=$2; shift; done\nprintf 'all:\\n\\techo built > out\\ninstall:\\n\\tmkdir -p %s/share\\n\\tcp out %s/share/out\\n' \"$p\" \"$p\" > Makefile\n";
    install_and_check("autotools", &[("configure", configure)]);
}
