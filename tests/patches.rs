//! A patch shipped beside the package definitions reaches the build.
#![cfg(unix)]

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

#[test]
fn update_ships_patches_and_install_applies_them() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    let src = temp.path().join("src");
    let prefix = temp.path().join("prefix");
    for dir in [&repo.join("packages"), &repo.join("patches"), &src] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(src.join("word"), "old\n").unwrap();
    std::fs::write(
        repo.join("patches/word.patch"),
        "--- a/word\n+++ b/word\n@@ -1 +1 @@\n-old\n+new\n",
    )
    .unwrap();
    let body = serde_json::json!({
        "name": "foo",
        "version": "1.0",
        "source": { "type": "local", "path": src },
        "patches": ["word.patch"],
        "build_system": "custom",
        "build_commands": [
            "mkdir -p \"$TSI_INSTALL_DIR/share\"",
            "cp word \"$TSI_INSTALL_DIR/share/word\""
        ],
    });
    std::fs::write(repo.join("packages/foo.json"), body.to_string()).unwrap();

    let packages = repo.join("packages");
    tsi(&prefix, &["update", "--local", packages.to_str().unwrap()]);
    tsi(&prefix, &["install", "foo"]);

    let word = prefix.join("install/foo-1.0/share/word");
    assert_eq!(std::fs::read_to_string(word).unwrap(), "new\n");
}
