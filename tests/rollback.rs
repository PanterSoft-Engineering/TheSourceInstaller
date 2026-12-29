//! `tsi rollback`: restoring the version an upgrade kept on disk.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tsi::core::database::{Database, PreviousVersion};
use tsi::ops::{link, rollback};

fn tsi(prefix: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tsi"))
        .args(args)
        .args(["--prefix", prefix.to_str().unwrap()])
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

/// Creates `install/<name>-<version>/bin/<name>` and returns the dir.
fn make_version(prefix: &Path, name: &str, version: &str) -> PathBuf {
    let dir = prefix.join("install").join(format!("{name}-{version}"));
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    let bin = dir.join("bin").join(name);
    std::fs::write(&bin, version).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    dir
}

// Only the unix-only links test reads link targets; on Windows it would be dead code.
#[cfg(unix)]
fn link_target(prefix: &Path, name: &str) -> PathBuf {
    std::fs::read_link(prefix.join("install/bin").join(name)).unwrap()
}

/// Simulates what `tsi upgrade` does once the new version is built.
fn upgrade(prefix: &Path, db: &mut Database, name: &str, new_version: &str) {
    let old = db.get(name).unwrap().clone();
    let new_dir = make_version(prefix, name, new_version);
    link::create_symlinks(&new_dir, &prefix.join("install")).unwrap();
    db.add(name, new_version, &new_dir, &[]).unwrap();
    rollback::keep_old_install(
        name,
        PreviousVersion {
            version: old.version,
            install_path: old.install_path,
            build_id: old.build_id,
            dependencies: Some(old.dependencies),
        },
        prefix,
        db,
    )
    .unwrap();
}

fn install(prefix: &Path, db: &mut Database, name: &str, version: &str) -> PathBuf {
    let dir = make_version(prefix, name, version);
    link::create_symlinks(&dir, &prefix.join("install")).unwrap();
    db.add(name, version, &dir, &[]).unwrap();
    dir
}

#[cfg(unix)]
#[test]
fn rollback_after_upgrade_restores_links_and_db() {
    let temp = tempfile::tempdir().unwrap();
    let prefix = temp.path();
    let mut db = Database::new(&prefix.join("db")).unwrap();
    let v1 = install(prefix, &mut db, "foo", "1.0");
    upgrade(prefix, &mut db, "foo", "2.0");
    let v2 = prefix.join("install/foo-2.0");

    assert!(v1.exists(), "upgrade must keep the old version on disk");
    assert_eq!(link_target(prefix, "foo"), v2.join("bin/foo"));
    assert_eq!(
        db.get("foo").unwrap().previous.as_ref().unwrap().version,
        "1.0"
    );

    let out = tsi(prefix, &["rollback", "foo"]);
    assert!(out.status.success(), "{}", combined(&out));

    assert_eq!(link_target(prefix, "foo"), v1.join("bin/foo"));
    let db = Database::new(&prefix.join("db")).unwrap();
    let pkg = db.get("foo").unwrap();
    assert_eq!(pkg.version, "1.0");
    assert_eq!(pkg.install_path, v1.to_string_lossy());
    assert_eq!(pkg.previous.as_ref().unwrap().version, "2.0");
    assert!(v2.exists());

    // A second rollback swaps back.
    let out = tsi(prefix, &["rollback", "foo"]);
    assert!(out.status.success(), "{}", combined(&out));
    assert_eq!(link_target(prefix, "foo"), v2.join("bin/foo"));
}

#[test]
fn rollback_without_previous_version_errors() {
    let temp = tempfile::tempdir().unwrap();
    let prefix = temp.path();
    let mut db = Database::new(&prefix.join("db")).unwrap();
    install(prefix, &mut db, "foo", "1.0");

    let out = tsi(prefix, &["rollback", "foo"]);
    assert!(!out.status.success());
    assert!(
        combined(&out).contains("no previous version"),
        "{}",
        combined(&out)
    );

    let out = tsi(prefix, &["rollback", "missing"]);
    assert!(!out.status.success());
    assert!(
        combined(&out).contains("not installed"),
        "{}",
        combined(&out)
    );
}

#[test]
fn uninstall_removes_current_and_previous() {
    let temp = tempfile::tempdir().unwrap();
    let prefix = temp.path();
    let mut db = Database::new(&prefix.join("db")).unwrap();
    let v1 = install(prefix, &mut db, "foo", "1.0");
    upgrade(prefix, &mut db, "foo", "2.0");
    let v2 = prefix.join("install/foo-2.0");

    let out = tsi(prefix, &["uninstall", "foo"]);
    assert!(out.status.success(), "{}", combined(&out));
    assert!(!v1.exists());
    assert!(!v2.exists());
    assert!(Database::new(&prefix.join("db"))
        .unwrap()
        .get("foo")
        .is_none());
}

#[test]
fn a_third_upgrade_drops_the_oldest_version() {
    let temp = tempfile::tempdir().unwrap();
    let prefix = temp.path();
    let mut db = Database::new(&prefix.join("db")).unwrap();
    let v1 = install(prefix, &mut db, "foo", "1.0");
    upgrade(prefix, &mut db, "foo", "2.0");
    upgrade(prefix, &mut db, "foo", "3.0");

    assert!(!v1.exists(), "oldest version should be deleted");
    assert!(prefix.join("install/foo-2.0").exists());
    assert!(prefix.join("install/foo-3.0").exists());
    assert_eq!(
        db.get("foo").unwrap().previous.as_ref().unwrap().version,
        "2.0"
    );
}

#[test]
fn old_database_without_previous_field_loads() {
    let temp = tempfile::tempdir().unwrap();
    let db_dir = temp.path().join("db");
    std::fs::create_dir_all(&db_dir).unwrap();
    std::fs::write(
        db_dir.join("installed.json"),
        r#"{"schema_version":1,"installed":[{"name":"foo","version":"1.0","install_path":"/x","installed_at":0,"dependencies":[]}]}"#,
    )
    .unwrap();
    let db = Database::new(&db_dir).unwrap();
    assert!(db.get("foo").unwrap().previous.is_none());
}

#[test]
fn rollback_brings_back_the_dependencies_of_that_version() {
    let temp = tempfile::tempdir().unwrap();
    let prefix = temp.path();
    let mut db = Database::new(&prefix.join("db")).unwrap();
    let v1 = install(prefix, &mut db, "foo", "1.0");
    db.add("foo", "1.0", &v1, &["openssl".into()]).unwrap();
    upgrade(prefix, &mut db, "foo", "2.0"); // depends on nothing
    rollback::rollback_package("foo", prefix, &mut db).unwrap();
    assert_eq!(db.get("foo").unwrap().dependencies, ["openssl"]);
    rollback::rollback_package("foo", prefix, &mut db).unwrap();
    assert!(db.get("foo").unwrap().dependencies.is_empty());
}

#[test]
fn a_rollback_that_fails_at_the_views_can_still_be_undone() {
    let temp = tempfile::tempdir().unwrap();
    let prefix = temp.path();
    let mut db = Database::new(&prefix.join("db")).unwrap();
    install(prefix, &mut db, "foo", "1.0");
    upgrade(prefix, &mut db, "foo", "2.0");
    // A file where the directory of the views belongs.
    let _ = std::fs::remove_dir_all(prefix.join("views"));
    std::fs::write(prefix.join("views"), "").unwrap();

    assert!(rollback::rollback_package("foo", prefix, &mut db).is_err());

    let foo = db.get("foo").unwrap();
    assert_eq!(foo.version, "1.0");
    assert_eq!(foo.previous.as_ref().unwrap().version, "2.0");
}
