//! `tsi lock` and `tsi install --locked` against a throwaway prefix. Package
//! sources point at an unresolvable host, so any attempted build would fail:
//! "nothing was built" is checked through the absence of `prefix/sources`.

use std::path::Path;
use std::process::{Command, Output};

use tsi::core::lockfile::LockFile;

fn tsi(prefix: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tsi"))
        .args(args)
        .args(["--prefix", prefix.to_str().unwrap()])
        .env("TSI_FETCH_ATTEMPTS", "1")
        .output()
        .unwrap()
}

fn combined(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

/// Writes a definition at version 1.0.0 with an optional sha256.
fn write_def(dir: &Path, name: &str, deps: &[&str], sha: Option<&str>) {
    std::fs::create_dir_all(dir).unwrap();
    let mut source = serde_json::json!({
        "type": "tarball",
        "url": format!("https://example.invalid/{name}-1.0.0.tar.gz"),
    });
    if let Some(s) = sha {
        source["sha256"] = serde_json::json!(s);
    }
    let body = serde_json::json!({
        "name": name,
        "version": "1.0.0",
        "description": "fixture",
        "source": source,
        "dependencies": deps,
        "build_system": "make",
    });
    std::fs::write(dir.join(format!("{name}.json")), body.to_string()).unwrap();
}

fn seed_db(prefix: &Path, pkgs: &[(&str, &[&str])]) {
    let db_dir = prefix.join("db");
    std::fs::create_dir_all(&db_dir).unwrap();
    let installed: Vec<serde_json::Value> = pkgs
        .iter()
        .map(|(name, deps)| {
            serde_json::json!({
                "name": name,
                "version": "1.0.0",
                "install_path": prefix.join("install").join(name).to_string_lossy(),
                "installed_at": 0,
                "dependencies": deps,
            })
        })
        .collect();
    let body = serde_json::json!({ "schema_version": 1, "installed": installed });
    std::fs::write(db_dir.join("installed.json"), body.to_string()).unwrap();
}

fn load_defs(prefix: &Path, defs: &Path) {
    let up = tsi(prefix, &["update", "--local", defs.to_str().unwrap()]);
    assert!(up.status.success(), "{}", combined(&up));
}

const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

#[test]
fn lock_is_sorted_deterministic_and_round_trips() {
    let temp = tempfile::tempdir().unwrap();
    let defs = temp.path().join("defs");
    write_def(&defs, "zlib", &[], Some(SHA_A));
    write_def(&defs, "curl", &["zlib"], None);
    let prefix = temp.path().join("prefix");
    load_defs(&prefix, &defs);
    seed_db(&prefix, &[("zlib", &[]), ("curl", &["zlib"])]);

    let first = temp.path().join("one.lock");
    let second = temp.path().join("two.lock");
    for out in [&first, &second] {
        let o = tsi(&prefix, &["lock", "--output", out.to_str().unwrap()]);
        assert!(o.status.success(), "{}", combined(&o));
    }
    let text = std::fs::read_to_string(&first).unwrap();
    assert_eq!(text, std::fs::read_to_string(&second).unwrap());
    assert!(text.contains("lock_version = 1"), "{text}");

    let lock = LockFile::parse(&text).unwrap();
    let names: Vec<&str> = lock.packages.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, vec!["curl", "zlib"]);
    assert_eq!(lock.packages[0].dependencies, vec!["zlib"]);
    assert_eq!(lock.packages[0].sha256, None);
    assert_eq!(lock.packages[1].sha256.as_deref(), Some(SHA_A));
    assert_eq!(
        lock.packages[1].url.as_deref(),
        Some("https://example.invalid/zlib-1.0.0.tar.gz")
    );
    assert_eq!(LockFile::parse(&lock.to_toml().unwrap()).unwrap(), lock);
}

#[test]
fn locked_install_with_everything_installed_skips_and_warns_about_missing_sha() {
    let temp = tempfile::tempdir().unwrap();
    let defs = temp.path().join("defs");
    write_def(&defs, "zlib", &[], None);
    let prefix = temp.path().join("prefix");
    load_defs(&prefix, &defs);
    seed_db(&prefix, &[("zlib", &[])]);

    let lock = temp.path().join("tsi.lock");
    let o = tsi(&prefix, &["lock", "--output", lock.to_str().unwrap()]);
    assert!(o.status.success(), "{}", combined(&o));

    let o = tsi(&prefix, &["install", "--locked", lock.to_str().unwrap()]);
    let text = combined(&o);
    assert!(o.status.success(), "{text}");
    assert!(text.contains("no sha256"), "{text}");
    assert!(text.contains("already installed"), "{text}");
    assert!(!prefix.join("sources").exists());
}

#[test]
fn locked_install_fails_on_sha_mismatch_without_building() {
    let temp = tempfile::tempdir().unwrap();
    let defs = temp.path().join("defs");
    write_def(&defs, "zlib", &[], Some(SHA_A));
    write_def(&defs, "curl", &["zlib"], Some(SHA_A));
    let prefix = temp.path().join("prefix");
    load_defs(&prefix, &defs);
    seed_db(&prefix, &[("zlib", &[]), ("curl", &["zlib"])]);
    let lock = temp.path().join("tsi.lock");
    assert!(tsi(&prefix, &["lock", "--output", lock.to_str().unwrap()])
        .status
        .success());

    // Fresh machine: nothing installed, definitions have since changed.
    let other = temp.path().join("other");
    let defs2 = temp.path().join("defs2");
    write_def(&defs2, "zlib", &[], Some(SHA_B));
    write_def(&defs2, "curl", &["zlib"], Some(SHA_B));
    load_defs(&other, &defs2);

    let o = tsi(&other, &["install", "--locked", lock.to_str().unwrap()]);
    let text = combined(&o);
    assert!(!o.status.success(), "{text}");
    assert!(text.contains("zlib@1.0.0: sha256 differs"), "{text}");
    assert!(text.contains("curl@1.0.0: sha256 differs"), "{text}");
    assert!(!other.join("sources").exists(), "nothing may be fetched");
}

#[test]
fn locked_install_fails_when_the_locked_version_is_gone() {
    let temp = tempfile::tempdir().unwrap();
    let defs = temp.path().join("defs");
    write_def(&defs, "zlib", &[], Some(SHA_A));
    let prefix = temp.path().join("prefix");
    load_defs(&prefix, &defs);

    let lock = temp.path().join("tsi.lock");
    std::fs::write(
        &lock,
        format!(
            "lock_version = 1\ntsi_version = \"0\"\n\n[[package]]\nname = \"zlib\"\nversion = \"9.9.9\"\nsource_type = \"tarball\"\nurl = \"https://example.invalid/zlib-9.9.9.tar.gz\"\nsha256 = \"{SHA_A}\"\ndependencies = []\n\n[[package]]\nname = \"ghost\"\nversion = \"1.0.0\"\nsource_type = \"tarball\"\ndependencies = []\n"
        ),
    )
    .unwrap();

    let o = tsi(&prefix, &["install", "--locked", lock.to_str().unwrap()]);
    let text = combined(&o);
    assert!(!o.status.success(), "{text}");
    assert!(text.contains("zlib@9.9.9"), "{text}");
    assert!(text.contains("ghost@1.0.0"), "{text}");
    assert!(!prefix.join("sources").exists());
}
