//! What a developer does around an install: look before building, use the result
//! in their own project, and learn when an upgrade left something behind.
//! Packages build from a local directory with shell commands; nothing is downloaded.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Fixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
    prefix: PathBuf,
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).to_string()
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("defs")).unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/README"), "fixture").unwrap();
        let prefix = root.join("prefix");
        Fixture {
            _temp: temp,
            root,
            prefix,
        }
    }

    fn tsi(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_tsi"))
            .args(args)
            .env("TSI_PREFIX", &self.prefix)
            .output()
            .unwrap()
    }

    /// Runs a command that must succeed; returns (stdout, stderr).
    fn ok(&self, args: &[&str]) -> (String, String) {
        let out = self.tsi(args);
        assert!(out.status.success(), "{args:?}: {}", text(&out.stderr));
        (text(&out.stdout), text(&out.stderr))
    }

    /// Publishes a package with one or more versions, newest first. Its program
    /// `bin/<name>` prints the version.
    fn publish(&self, name: &str, versions: &[&str], deps: &[&str], build_deps: &[&str]) {
        let versions: Vec<_> = versions
            .iter()
            .map(|v| {
                serde_json::json!({
                    "version": v,
                    "description": "fixture",
                    "source": { "type": "local", "path": self.root.join("src") },
                    "dependencies": deps,
                    "build_dependencies": build_deps,
                    "build_system": "custom",
                    "build_commands": [
                        "mkdir -p \"$TSI_INSTALL_DIR/bin\"",
                        format!("printf '#!/bin/sh\\necho {v}\\n' > \"$TSI_INSTALL_DIR/bin/{name}\""),
                        format!("chmod +x \"$TSI_INSTALL_DIR/bin/{name}\""),
                    ],
                })
            })
            .collect();
        let body = serde_json::json!({ "name": name, "versions": versions });
        let defs = self.root.join("defs");
        std::fs::write(defs.join(format!("{name}.json")), body.to_string()).unwrap();
        self.ok(&["update", "--local", defs.to_str().unwrap()]);
    }
}

#[test]
fn dry_run_lists_the_build_order_and_changes_nothing() {
    let f = Fixture::new();
    f.publish("lib", &["1.0"], &[], &[]);
    f.publish("app", &["1.0"], &["lib"], &[]);

    let (stdout, _) = f.ok(&["install", "--dry-run", "app", "lib"]);

    assert_eq!(stdout, "lib@1.0\napp@1.0\n");
    assert!(!f.prefix.join("install").exists());
    assert!(!f.prefix.join("sources").exists());
    assert!(!f.prefix.join("db").exists());
}

#[test]
fn dry_run_shows_which_version_is_replaced() {
    let f = Fixture::new();
    f.publish("app", &["2.0", "1.0"], &[], &[]);
    f.ok(&["install", "app@1.0"]);

    let (stdout, _) = f.ok(&["install", "--dry-run", "app@2.0"]);
    assert_eq!(stdout, "app@2.0  (replaces 1.0)\n");

    let (stdout, _) = f.ok(&["install", "--dry-run", "app"]);
    assert_eq!(stdout, "");
}

#[test]
fn run_finds_installed_programs_and_passes_the_exit_status_on() {
    let f = Fixture::new();
    f.publish("app", &["1.0"], &[], &[]);
    f.ok(&["install", "app"]);

    assert_eq!(f.ok(&["run", "app"]).0, "1.0\n");
    assert_eq!(f.ok(&["run", "--", "app"]).0, "1.0\n");
    let out = f.tsi(&["run", "sh", "-c", "exit 7"]);
    assert_eq!(out.status.code(), Some(7));
}

#[test]
fn env_output_can_be_evaluated_by_a_shell() {
    let f = Fixture::new();
    f.publish("app", &["1.0"], &[], &[]);
    f.ok(&["install", "app"]);

    let out = Command::new("sh")
        .args(["-c", "eval \"$(\"$TSI\" env)\" && app && echo \"$LDFLAGS\""])
        .env("TSI", env!("CARGO_BIN_EXE_tsi"))
        .env("TSI_PREFIX", &f.prefix)
        .output()
        .unwrap();

    let stdout = text(&out.stdout);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(stdout.starts_with("1.0\n"), "{stdout}");
    let rpath = format!("-Wl,-rpath,{}", f.prefix.join("install/lib").display());
    assert!(stdout.contains(&rpath), "{stdout}");
}

#[test]
fn upgrade_builds_a_library_before_the_package_that_uses_it() {
    let f = Fixture::new();
    f.publish("zlib", &["1.0"], &[], &[]);
    f.publish("app", &["1.0"], &["zlib"], &[]);
    f.ok(&["install", "app"]);
    f.publish("zlib", &["2.0", "1.0"], &[], &[]);
    f.publish("app", &["2.0", "1.0"], &["zlib"], &[]);

    let (_, stderr) = f.ok(&["upgrade", "app", "zlib"]);

    let zlib = stderr.find("Upgrading zlib").unwrap();
    let app = stderr.find("Upgrading app").unwrap();
    assert!(zlib < app, "{stderr}");
    // app was rebuilt after zlib, so nothing is out of step.
    assert!(!stderr.contains("Built against the previous"), "{stderr}");
}

#[test]
fn upgrade_names_the_packages_it_left_on_the_old_library() {
    let f = Fixture::new();
    f.publish("lib", &["1.0"], &[], &[]);
    f.publish("app", &["1.0"], &["lib"], &[]);
    f.publish("tool", &["1.0"], &[], &["lib"]);
    f.ok(&["install", "app", "tool"]);
    f.publish("lib", &["2.0", "1.0"], &[], &[]);

    let (_, stderr) = f.ok(&["upgrade", "lib"]);

    assert!(
        stderr.contains("Built against the previous lib: app@1.0\n"),
        "{stderr}"
    );
    assert!(
        stderr.contains("tsi install --force app@1.0\n"),
        "a build-time user must not be listed: {stderr}"
    );
}

#[test]
fn replacing_a_library_and_its_user_together_warns_about_nothing() {
    let f = Fixture::new();
    f.publish("lib", &["2.0", "1.0"], &[], &[]);
    f.publish("app", &["2.0", "1.0"], &["lib"], &[]);
    f.ok(&["install", "lib@1.0", "app@1.0"]);

    let (_, stderr) = f.ok(&["install", "lib@2.0", "app@2.0"]);
    assert!(!stderr.contains("Built against the previous"), "{stderr}");
}

#[test]
fn dry_run_sees_the_versions_planned_by_earlier_specs() {
    let f = Fixture::new();
    f.publish("lib", &["2.0", "1.0"], &[], &[]);
    f.publish("app", &["1.0"], &["lib"], &[]);

    let (stdout, _) = f.ok(&["install", "--dry-run", "app", "lib@1.0"]);
    assert_eq!(stdout, "lib@2.0\napp@1.0\nlib@1.0  (replaces 2.0)\n");
}

#[test]
fn a_failed_upgrade_still_names_what_the_replaced_library_affects() {
    let f = Fixture::new();
    f.publish("lib", &["1.0"], &[], &[]);
    f.publish("app", &["1.0"], &["lib"], &[]);
    f.ok(&["install", "app"]);
    f.publish("lib", &["2.0", "1.0"], &[], &[]);
    f.publish("app", &["2.0", "1.0"], &["lib"], &[]);
    // Break app 2.0 only.
    let def = f.prefix.join("packages/app.json");
    let mut v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&def).unwrap()).unwrap();
    v["versions"][0]["build_commands"] = serde_json::json!(["false"]);
    std::fs::write(&def, v.to_string()).unwrap();

    let out = f.tsi(&["upgrade"]);
    let err = text(&out.stderr);
    assert!(!out.status.success(), "{err}");
    assert!(
        err.contains("Built against the previous lib: app@1.0\n"),
        "{err}"
    );
}

#[test]
fn upgrade_order_follows_dependencies_through_current_packages() {
    let f = Fixture::new();
    f.publish("zlib", &["1.0"], &[], &[]);
    f.publish("mid", &["1.0"], &["zlib"], &[]);
    f.publish("app", &["1.0"], &["mid"], &[]);
    f.ok(&["install", "app"]);
    f.publish("zlib", &["2.0", "1.0"], &[], &[]);
    f.publish("app", &["2.0", "1.0"], &["mid"], &[]);

    let (_, stderr) = f.ok(&["upgrade", "app", "zlib"]);
    let zlib = stderr.find("Upgrading zlib").unwrap();
    assert!(zlib < stderr.find("Upgrading app").unwrap(), "{stderr}");
}

#[test]
fn a_dependent_whose_version_is_gone_is_sent_to_upgrade() {
    let f = Fixture::new();
    f.publish("lib", &["1.0"], &[], &[]);
    f.publish("app", &["1.0"], &["lib"], &[]);
    f.ok(&["install", "app"]);
    f.publish("lib", &["2.0"], &[], &[]);
    f.publish("app", &["2.0"], &["lib"], &[]);

    let (_, stderr) = f.ok(&["upgrade", "lib"]);
    assert!(stderr.contains("tsi upgrade app\n"), "{stderr}");
    assert!(!stderr.contains("--force app@1.0"), "{stderr}");
}

#[test]
fn a_version_for_another_platform_does_not_stop_the_upgrade() {
    let f = Fixture::new();
    f.publish("app", &["1.0"], &[], &[]);
    f.publish("elsewhere", &["1.0"], &[], &[]);
    f.publish("other", &["1.0"], &[], &[]);
    f.ok(&["install", "app", "elsewhere", "other"]);
    f.publish("app", &["3.0", "2.0", "1.0"], &[], &[]);
    f.publish("elsewhere", &["2.0"], &[], &[]);
    f.publish("other", &["2.0", "1.0"], &[], &[]);
    // app 3.0 and every version of elsewhere are for some other system.
    for name in ["app", "elsewhere"] {
        let def = f.prefix.join(format!("packages/{name}.json"));
        let mut v: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&def).unwrap()).unwrap();
        v["versions"][0]["platforms"] = serde_json::json!(["plan9"]);
        std::fs::write(&def, v.to_string()).unwrap();
    }

    let (_, stderr) = f.ok(&["upgrade"]);

    assert!(stderr.contains("elsewhere has no version for this platform"));
    assert_eq!(f.ok(&["run", "app"]).0, "2.0\n");
    assert_eq!(f.ok(&["run", "other"]).0, "2.0\n");
}

#[test]
fn info_lists_every_version_and_offers_json() {
    let f = Fixture::new();
    f.publish("app", &["2.0", "1.0"], &[], &[]);

    let (_, stderr) = f.ok(&["info", "app"]);
    assert!(stderr.contains("Available versions: 2.0, 1.0"), "{stderr}");

    let (stdout, _) = f.ok(&["info", "app@1.0", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(v["version"], "1.0");
    assert_eq!(v["versions"], serde_json::json!(["2.0", "1.0"]));

    let (stdout, _) = f.ok(&["search", "app", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(v[0]["name"], "app");
}

#[test]
fn a_misspelled_name_or_version_gets_a_useful_error() {
    let f = Fixture::new();
    f.publish("openssl", &["3.0"], &[], &[]);

    let out = f.tsi(&["install", "opnessl"]);
    assert!(!out.status.success());
    let err = text(&out.stderr);
    assert!(err.contains("Did you mean: openssl?"), "{err}");

    let out = f.tsi(&["install", "openssl@9"]);
    assert!(!out.status.success());
    let err = text(&out.stderr);
    assert!(err.contains("newest versions of openssl: 3.0"), "{err}");
}

#[test]
fn bash_completion_knows_installed_packages_and_all_versions() {
    let f = Fixture::new();
    f.publish("app", &["2.0", "1.0"], &["lib"], &[]);
    f.publish("lib", &["1.0"], &[], &[]);
    f.ok(&["install", "app"]);

    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("completions/tsi.bash");
    let bin_dir = Path::new(env!("CARGO_BIN_EXE_tsi")).parent().unwrap();
    let path = format!(
        "{}:{}",
        bin_dir.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let out = Command::new("bash")
        .args(["-c", ". \"$1\"; _tsi_installed; _tsi_versions \"$2\" app"])
        .arg("bash")
        .arg(&script)
        .arg(f.prefix.join("packages"))
        .env("PATH", path)
        .env("TSI_PREFIX", &f.prefix)
        .output()
        .unwrap();
    assert_eq!(
        text(&out.stdout),
        "lib\napp\n2.0 1.0 ",
        "{}",
        text(&out.stderr)
    );
}

#[test]
fn installer_puts_installed_programs_on_path_and_can_undo_it() {
    let f = Fixture::new();
    // The script without its last line (`main "$@"`): functions only.
    let script =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("tsi-bootstrap.sh"))
            .unwrap();
    let functions = script.trim_end().strip_suffix("main \"$@\"").unwrap();
    let lib = f.root.join("installer.sh");
    std::fs::write(&lib, functions).unwrap();
    assert!(script
        .contains("if setup_path \"$PREFIX/install/bin\" && setup_path \"$PREFIX/bin\"; then"));

    let home = f.root.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let run = |body: &str| {
        let out = Command::new("sh")
            .args(["-c", &format!(". \"{}\"; {body}", lib.display())])
            .env("HOME", &home)
            .env("SHELL", "/bin/zsh")
            .env_remove("ZDOTDIR")
            .env_remove("TSI_NO_MODIFY_PATH")
            .env_remove("PREFIX")
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", text(&out.stderr));
    };
    let profile = || std::fs::read_to_string(home.join(".zshrc")).unwrap();

    let setup = "setup_path \"$HOME/.tsi/install/bin\" && setup_path \"$HOME/.tsi/bin\"";
    run(setup);
    run(setup);
    assert_eq!(profile().matches("$HOME/.tsi/install/bin:").count(), 1);
    assert_eq!(profile().matches("$HOME/.tsi/bin:").count(), 1);

    run("remove_path_setup");
    assert!(!profile().contains(".tsi"), "{}", profile());
}

#[test]
fn upgrade_understands_dependencies_with_a_version() {
    let f = Fixture::new();
    f.publish("lib", &["1.0"], &[], &[]);
    f.publish("app", &["1.0"], &["lib@1.0"], &[]);
    f.publish("tool", &["1.0"], &["lib@1.0"], &[]);
    f.ok(&["install", "app", "tool"]);
    f.publish("lib", &["2.0", "1.0"], &[], &[]);
    f.publish("app", &["2.0", "1.0"], &["lib@2.0"], &[]);

    let (_, stderr) = f.ok(&["upgrade", "app", "lib"]);

    let lib = stderr.find("Upgrading lib").unwrap();
    let app = stderr.find("Upgrading app").unwrap();
    assert!(lib < app, "{stderr}");
    assert!(
        stderr.contains("Built against the previous lib: tool@1.0\n"),
        "{stderr}"
    );
}
