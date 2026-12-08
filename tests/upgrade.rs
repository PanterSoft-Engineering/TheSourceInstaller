//! `tsi upgrade` against a throwaway prefix. Packages build from a local source
//! directory with shell commands, so nothing is downloaded or compiled.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tsi::core::database::Database;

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

fn ok(prefix: &Path, args: &[&str]) -> String {
    let out = tsi(prefix, args);
    assert!(out.status.success(), "{args:?}: {}", combined(&out));
    combined(&out)
}

struct Fixture {
    _temp: tempfile::TempDir,
    defs: PathBuf,
    src: PathBuf,
    prefix: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let defs = temp.path().join("defs");
        let src = temp.path().join("src");
        let prefix = temp.path().join("prefix");
        std::fs::create_dir_all(&defs).unwrap();
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("README"), "fixture").unwrap();
        Fixture {
            _temp: temp,
            defs,
            src,
            prefix,
        }
    }

    /// Publishes `name` at `version` and reloads the definitions. The installed
    /// program is a file `bin/<name>` that holds the version.
    fn publish(&self, name: &str, version: &str, deps: &[&str], broken: bool) {
        let mut commands = vec![
            "mkdir -p \"$TSI_INSTALL_DIR/bin\"".to_string(),
            format!("printf {version} > \"$TSI_INSTALL_DIR/bin/{name}\""),
            format!("chmod +x \"$TSI_INSTALL_DIR/bin/{name}\""),
        ];
        if broken {
            commands.push("false".to_string());
        }
        let body = serde_json::json!({
            "name": name,
            "version": version,
            "description": "fixture",
            "source": { "type": "local", "path": self.src },
            "dependencies": deps,
            "build_system": "custom",
            "build_commands": commands,
        });
        std::fs::write(self.defs.join(format!("{name}.json")), body.to_string()).unwrap();
        ok(
            &self.prefix,
            &["update", "--local", self.defs.to_str().unwrap()],
        );
    }

    fn db(&self) -> Database {
        Database::new(&self.prefix.join("db")).unwrap()
    }

    fn version(&self, name: &str) -> String {
        self.db().get(name).unwrap().version.clone()
    }

    /// What the linked program says, i.e. which version a user would run.
    fn linked(&self, name: &str) -> String {
        std::fs::read_to_string(self.prefix.join("install/bin").join(name)).unwrap()
    }
}

#[test]
fn upgrade_installs_the_new_version_and_keeps_the_old_for_rollback() {
    let f = Fixture::new();
    f.publish("foo", "1.0", &[], false);
    ok(&f.prefix, &["install", "foo"]);
    f.publish("foo", "2.0", &[], false);

    ok(&f.prefix, &["upgrade", "foo"]);

    assert_eq!(f.version("foo"), "2.0");
    assert_eq!(f.linked("foo"), "2.0");
    assert_eq!(
        f.db()
            .get("foo")
            .unwrap()
            .previous
            .as_ref()
            .unwrap()
            .version,
        "1.0"
    );

    ok(&f.prefix, &["rollback", "foo"]);
    assert_eq!(f.linked("foo"), "1.0");
}

#[test]
fn a_failed_upgrade_leaves_the_old_version_installed_and_linked() {
    let f = Fixture::new();
    f.publish("foo", "1.0", &[], false);
    ok(&f.prefix, &["install", "foo"]);
    f.publish("foo", "2.0", &[], true);

    let out = tsi(&f.prefix, &["upgrade", "foo"]);

    assert!(!out.status.success(), "{}", combined(&out));
    assert_eq!(f.version("foo"), "1.0");
    assert_eq!(f.linked("foo"), "1.0");
}

#[test]
fn upgrade_without_names_upgrades_only_what_is_outdated() {
    let f = Fixture::new();
    f.publish("foo", "1.0", &[], false);
    f.publish("bar", "1.0", &[], false);
    ok(&f.prefix, &["install", "foo"]);
    ok(&f.prefix, &["install", "bar"]);
    f.publish("foo", "2.0", &[], false);

    let text = ok(&f.prefix, &["upgrade"]);

    assert!(text.contains("bar 1.0 is already up to date"), "{text}");
    assert_eq!(f.version("foo"), "2.0");
    assert_eq!(f.version("bar"), "1.0");
}

#[test]
fn upgrade_installs_a_dependency_the_new_version_added() {
    let f = Fixture::new();
    f.publish("foo", "1.0", &[], false);
    ok(&f.prefix, &["install", "foo"]);
    f.publish("lib", "1.0", &[], false);
    f.publish("foo", "2.0", &["lib"], false);

    ok(&f.prefix, &["upgrade", "foo"]);

    assert_eq!(f.version("lib"), "1.0");
    assert_eq!(f.version("foo"), "2.0");
}

#[test]
fn upgrade_reports_what_it_cannot_upgrade() {
    let f = Fixture::new();
    f.publish("foo", "1.0", &[], false);

    let text = ok(&f.prefix, &["upgrade"]);
    assert!(text.contains("Nothing to upgrade"), "{text}");

    let text = ok(&f.prefix, &["upgrade", "foo"]);
    assert!(text.contains("foo is not installed"), "{text}");
}
