//! The build cache as two machines see it: one builds, the other restores.
//! Archives come from a server on localhost, since only a source with a checksum
//! has a build identity.
#![cfg(unix)]

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

struct Fixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
    port: u16,
    sha256: String,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        std::fs::create_dir(root.join("defs")).unwrap();

        let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
            Vec::new(),
            flate2::Compression::fast(),
        ));
        let mut header = tar::Header::new_gnu();
        header.set_size(3);
        header.set_mode(0o644);
        tar.append_data(&mut header, "src-1/README", &b"hi\n"[..])
            .unwrap();
        let archive = tar.into_inner().unwrap().finish().unwrap();
        let sha256 = tsi::util::sha256::sha256_hex(&archive);

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut stream = stream;
                let _ = stream.read(&mut [0u8; 2048]);
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    archive.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&archive);
            }
        });
        Fixture {
            _temp: temp,
            root,
            port,
            sha256,
        }
    }

    /// Every build of the package appends a line to `built.log`.
    fn publish(&self, name: &str, deps: &[&str], commands: &[&str]) {
        self.publish_version(name, "1", deps, commands);
    }

    fn publish_version(&self, name: &str, version: &str, deps: &[&str], commands: &[&str]) {
        let log = self.root.join("built.log");
        let mut all = vec![format!("echo {name} >> {}", log.display())];
        all.extend(commands.iter().map(|c| c.to_string()));
        let def = serde_json::json!({
            "name": name, "version": version,
            "source": {
                "type": "tarball",
                "url": format!("http://127.0.0.1:{}/{name}-{version}.tar.gz", self.port),
                "sha256": self.sha256,
            },
            "dependencies": deps,
            "build_system": "custom",
            "build_commands": all,
        });
        std::fs::write(self.root.join(format!("defs/{name}.json")), def.to_string()).unwrap();
    }

    fn run(&self, args: &[&str], cache: &Path) -> String {
        let (ok, text) = self.try_run(args, cache);
        assert!(ok, "{args:?}: {text}");
        text
    }

    fn try_run(&self, args: &[&str], cache: &Path) -> (bool, String) {
        let out = Command::new(env!("CARGO_BIN_EXE_tsi"))
            .args(args)
            .env("TSI_PREFIX", self.prefix())
            .env("TSI_CACHE_DIR", cache)
            .output()
            .unwrap();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        (out.status.success(), text)
    }

    fn prefix(&self) -> PathBuf {
        self.root.join("prefix")
    }

    fn cache(&self) -> PathBuf {
        self.root.join("cache")
    }

    /// The same prefix path on a machine that has nothing installed.
    fn fresh_machine(&self) {
        let _ = std::fs::remove_dir_all(self.prefix());
        self.run(
            &[
                "update",
                "--local",
                self.root.join("defs").to_str().unwrap(),
            ],
            &self.cache(),
        );
    }

    fn built(&self) -> Vec<String> {
        std::fs::read_to_string(self.root.join("built.log"))
            .unwrap_or_default()
            .lines()
            .map(String::from)
            .collect()
    }
}

const TOOL: &str = "mkdir -p $TSI_INSTALL_DIR/bin && printf '#!/bin/sh\\necho works\\n' > $TSI_INSTALL_DIR/bin/tool && chmod +x $TSI_INSTALL_DIR/bin/tool && ln -s tool $TSI_INSTALL_DIR/bin/alias";
const LIB: &str = "mkdir -p $TSI_INSTALL_DIR/lib && echo x > $TSI_INSTALL_DIR/lib/liblow.so.1";

fn works(f: &Fixture, program: &str) {
    let out = Command::new(f.prefix().join("install/bin").join(program))
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "works\n");
}

#[test]
fn a_second_machine_restores_instead_of_building() {
    let f = Fixture::new();
    f.publish("low", &[], &[LIB]);
    f.publish("tool", &["low"], &[TOOL]);
    f.fresh_machine();
    f.run(&["install", "tool"], &f.cache());
    assert_eq!(f.built(), ["low", "tool"]);

    f.fresh_machine();
    let text = f.run(&["install", "tool"], &f.cache());
    assert!(text.contains("Restored tool 1 from cache"), "{text}");
    assert_eq!(f.built(), ["low", "tool"], "nothing may be built again");
    works(&f, "tool");
    works(&f, "alias");
    // It is a normal installed package: removable, with its dependencies known.
    f.run(&["uninstall", "tool"], &f.cache());
    assert!(!f.prefix().join("install/bin/tool").exists());
}

#[test]
fn a_changed_dependency_rebuilds_what_uses_it() {
    let f = Fixture::new();
    f.publish("low", &[], &[LIB]);
    f.publish("tool", &["low"], &[TOOL]);
    f.fresh_machine();
    f.run(&["install", "tool"], &f.cache());

    f.publish("low", &[], &[LIB, "true"]);
    f.fresh_machine();
    f.run(&["install", "tool"], &f.cache());
    assert_eq!(f.built(), ["low", "tool", "low", "tool"]);
}

#[test]
fn force_builds_and_an_empty_variable_turns_the_cache_off() {
    let f = Fixture::new();
    f.publish("tool", &[], &[TOOL]);
    f.fresh_machine();
    f.run(&["install", "tool"], &f.cache());
    f.run(&["install", "--force", "tool"], &f.cache());
    assert_eq!(f.built().len(), 2);
    f.fresh_machine();
    f.run(&["install", "tool"], Path::new(""));
    assert_eq!(f.built().len(), 3);
}

#[test]
fn a_failed_forced_rebuild_keeps_the_working_install() {
    let f = Fixture::new();
    f.publish("tool", &[], &[TOOL]);
    f.fresh_machine();
    f.run(&["install", "tool"], &f.cache());

    // Fails after it has installed something, like a package whose own tools need it to build.
    let half = "mkdir -p $TSI_INSTALL_DIR/bin && echo half > $TSI_INSTALL_DIR/bin/tool && false";
    f.publish("tool", &[], &[half]);
    let defs = f.root.join("defs");
    f.run(&["update", "--local", defs.to_str().unwrap()], &f.cache());
    let (ok, text) = f.try_run(&["install", "--force", "tool"], &f.cache());
    assert!(!ok, "{text}");
    works(&f, "tool");

    // The same when an earlier attempt was killed before it could clean up.
    let install = f.prefix().join("install");
    std::fs::rename(install.join("tool-1"), install.join(".tool-1.previous")).unwrap();
    std::fs::create_dir(install.join("tool-1")).unwrap();
    assert!(!f.try_run(&["install", "--force", "tool"], &f.cache()).0);
    works(&f, "tool");

    f.publish("tool", &[], &[TOOL]);
    f.run(&["update", "--local", defs.to_str().unwrap()], &f.cache());
    f.run(&["install", "--force", "tool"], &f.cache());
    works(&f, "tool");
    assert!(!install.join(".tool-1.previous").exists());
}

#[test]
fn a_damaged_entry_is_built_again() {
    let f = Fixture::new();
    f.publish("tool", &[], &[TOOL]);
    f.fresh_machine();
    f.run(&["install", "tool"], &f.cache());
    let entry = std::fs::read_dir(f.cache().join("v1"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    std::fs::write(entry.join("files.tar.gz"), "broken").unwrap();

    f.fresh_machine();
    let text = f.run(&["install", "tool"], &f.cache());
    assert!(text.contains("is damaged"), "{text}");
    assert_eq!(f.built().len(), 2);
    works(&f, "tool");

    // The good copy replaced it, so the next machine restores.
    f.fresh_machine();
    f.run(&["install", "tool"], &f.cache());
    assert_eq!(f.built().len(), 2);
}

#[test]
fn upgrade_restores_too() {
    let f = Fixture::new();
    f.publish_version("tool", "2", &[], &[TOOL]);
    f.fresh_machine();
    f.run(&["install", "tool"], &f.cache());

    f.publish("tool", &[], &[TOOL]);
    f.fresh_machine();
    f.run(&["install", "tool"], &f.cache());
    f.publish_version("tool", "2", &[], &[TOOL]);
    f.run(
        &["update", "--local", f.root.join("defs").to_str().unwrap()],
        &f.cache(),
    );
    let text = f.run(&["upgrade", "tool"], &f.cache());
    assert!(text.contains("Restored tool 2 from cache"), "{text}");
    assert_eq!(f.built().len(), 2);
}

#[test]
fn a_changed_definition_does_not_reuse_the_old_tree() {
    let f = Fixture::new();
    // Like make: does nothing when the result is already in the source tree.
    let build = |text: &str| {
        format!("test -f out || echo {text} > out; mkdir -p $TSI_INSTALL_DIR/share && cp out $TSI_INSTALL_DIR/share/out")
    };
    f.publish("tool", &[], &[&build("old")]);
    f.fresh_machine();
    f.run(&["install", "tool"], &f.cache());
    f.run(&["uninstall", "tool"], &f.cache());
    f.publish("tool", &[], &[&build("new")]);
    f.run(
        &["update", "--local", f.root.join("defs").to_str().unwrap()],
        &f.cache(),
    );
    f.run(&["install", "tool"], &f.cache());
    let out = std::fs::read_to_string(f.prefix().join("install/share/out")).unwrap();
    assert_eq!(out, "new\n");
}

/// Without a checksum there is no identity, and nothing else notices another archive.
#[test]
fn a_corrected_address_is_used_without_a_checksum_too() {
    let f = Fixture::new();
    let publish = |file: &str| {
        let def = serde_json::json!({
            "name": "tool", "version": "1",
            "source": {"type": "tarball", "url": format!("http://127.0.0.1:{}/{file}", f.port)},
            "build_system": "custom",
            "build_commands": ["test ! -f out", "echo x > out",
                "mkdir -p $TSI_INSTALL_DIR/share && cp out $TSI_INSTALL_DIR/share/out"],
        });
        std::fs::write(f.root.join("defs/tool.json"), def.to_string()).unwrap();
    };
    let archive = f.prefix().join("sources/tool-1.tar.gz");
    publish("wrong.tar.gz");
    f.fresh_machine();
    f.run(&["install", "tool"], &f.cache());
    f.run(&["uninstall", "tool"], &f.cache());
    std::fs::write(&archive, "what the wrong address served").unwrap();

    publish("right.tar.gz");
    f.run(
        &["update", "--local", f.root.join("defs").to_str().unwrap()],
        &f.cache(),
    );
    f.run(&["install", "tool"], &f.cache());
    let used = tsi::util::sha256::sha256_file(&archive).unwrap();
    assert_eq!(used, f.sha256);
}

#[test]
fn a_retry_without_a_checksum_goes_on_in_the_same_tree() {
    let f = Fixture::new();
    let tries = f.root.join("tries");
    let def = serde_json::json!({
        "name": "tool", "version": "1",
        "source": {"type": "tarball", "url": format!("http://127.0.0.1:{}/t.tar.gz", f.port)},
        "build_system": "custom",
        "env": {"A": "1", "B": "2", "C": "3", "D": "4", "E": "5", "F": "6"},
        // Fails until the tree has been worked on three times.
        "build_commands": [
            format!("echo x >> tries; cp tries {}; test $(wc -l < tries) -ge 3", tries.display()),
            "mkdir -p $TSI_INSTALL_DIR/share && cp tries $TSI_INSTALL_DIR/share/"],
    });
    std::fs::write(f.root.join("defs/tool.json"), def.to_string()).unwrap();
    f.fresh_machine();
    for expected in [false, false, true] {
        let (ok, text) = f.try_run(&["install", "tool"], &f.cache());
        assert_eq!(ok, expected, "{text}");
    }
    assert_eq!(std::fs::read_to_string(&tries).unwrap(), "x\nx\nx\n");
}

#[test]
fn a_build_that_uses_an_undeclared_library_stays_out() {
    let f = Fixture::new();
    f.publish("low", &[], &[LIB]);
    f.publish(
        "leaky",
        &[],
        &["mkdir -p $TSI_INSTALL_DIR/bin && printf '\\177ELF\\0liblow.so.1\\0' > $TSI_INSTALL_DIR/bin/leaky"],
    );
    f.fresh_machine();
    f.run(&["install", "low"], &f.cache());
    let text = f.run(&["install", "leaky"], &f.cache());
    assert!(text.contains("does not declare: low"), "{text}");
    // Neither is what is built on top of it.
    f.publish("above", &["leaky"], &[TOOL]);
    f.run(
        &["update", "--local", f.root.join("defs").to_str().unwrap()],
        &f.cache(),
    );
    let text = f.run(&["install", "above"], &f.cache());
    assert!(text.contains("leaky has no build identity"), "{text}");
    let cached: Vec<String> = std::fs::read_dir(f.cache().join("v1"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(cached.len(), 1, "{cached:?}");
    assert!(cached[0].starts_with("low-1-"));
}

#[test]
fn a_tree_built_with_an_undeclared_library_is_not_reused() {
    let f = Fixture::new();
    f.publish("low", &[], &[LIB]);
    // Like make: what is already in the source tree counts as up to date.
    let low = f.prefix().join("install/lib/liblow.so.1");
    f.publish(
        "leaky",
        &[],
        &[&format!(
            "test -f out || {{ printf '\\177ELF\\0' > out; test ! -f {} || printf 'liblow.so.1\\0' >> out; }}; \
             mkdir -p $TSI_INSTALL_DIR/bin && cp out $TSI_INSTALL_DIR/bin/leaky",
            low.display()
        )],
    );
    f.fresh_machine();
    f.run(&["install", "low"], &f.cache());
    let text = f.run(&["install", "leaky"], &f.cache());
    assert!(text.contains("does not declare: low"), "{text}");
    f.run(&["uninstall", "leaky"], &f.cache());
    f.run(&["uninstall", "low"], &f.cache());
    f.run(&["install", "leaky"], &f.cache());
    let program = std::fs::read(f.prefix().join("install/leaky-1/bin/leaky")).unwrap();
    assert!(!program.ends_with(b"liblow.so.1\0"), "old tree reused");
}

#[test]
fn a_build_finds_only_the_packages_it_declares() {
    let f = Fixture::new();
    let lib = |name: &str| {
        format!("mkdir -p $TSI_INSTALL_DIR/bin $TSI_INSTALL_DIR/lib && echo x > $TSI_INSTALL_DIR/lib/lib{name} && printf '#!/bin/sh\\n' > $TSI_INSTALL_DIR/bin/{name}-config && chmod +x $TSI_INSTALL_DIR/bin/{name}-config")
    };
    f.publish("low", &[], &[&lib("low")]);
    f.publish("mid", &["low"], &[&lib("mid")]);
    f.publish("other", &[], &[&lib("other")]);
    f.publish(
        "app",
        &["mid"],
        &[
            "test -f $CMAKE_PREFIX_PATH/lib/libmid && test -f $CMAKE_PREFIX_PATH/lib/liblow",
            "mid-config && low-config",
            "test ! -e $CMAKE_PREFIX_PATH/lib/libother",
            "! command -v other-config",
            "mkdir -p $TSI_INSTALL_DIR/lib && echo app > $TSI_INSTALL_DIR/lib/libapp",
            "echo $CMAKE_PREFIX_PATH > $TSI_INSTALL_DIR/lib/view",
        ],
    );
    f.fresh_machine();
    f.run(&["install", "other"], &f.cache());
    // As for a user who has the installed programs in PATH.
    let shared = f.prefix().join("install/bin");
    let path = format!("{}:{}", shared.display(), std::env::var("PATH").unwrap());
    let out = Command::new(env!("CARGO_BIN_EXE_tsi"))
        .args(["install", "app"])
        .env("PATH", path)
        .env("TSI_PREFIX", f.prefix())
        .env("TSI_CACHE_DIR", f.cache())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    // The place the build recorded keeps working, also for the package's own files
    // and on a machine that restored it.
    let view = |f: &Fixture| {
        let file = f.prefix().join("install/lib/view");
        PathBuf::from(std::fs::read_to_string(file).unwrap().trim())
    };
    assert!(view(&f).join("lib/libmid").exists());
    assert!(view(&f).join("lib/libapp").exists());
    f.fresh_machine();
    let text = f.run(&["install", "app"], &f.cache());
    assert!(text.contains("Restored app 1 from cache"), "{text}");
    assert!(view(&f).join("lib/liblow").exists());
    assert!(view(&f).join("lib/libapp").exists());

    let kept = view(&f);
    f.run(&["uninstall", "app"], &f.cache());
    assert!(!kept.exists());
}

#[test]
fn a_failed_rebuild_keeps_what_the_installed_version_needs() {
    let f = Fixture::new();
    f.publish("low", &[], &[LIB]);
    f.publish("tool", &["low"], &[TOOL]);
    f.fresh_machine();
    f.run(&["install", "tool"], &f.cache());
    let view = f.prefix().join("views/tool-1");
    assert!(view.join("lib/liblow.so.1").exists());

    f.publish("tool", &[], &["exit 1"]);
    f.run(
        &["update", "--local", f.root.join("defs").to_str().unwrap()],
        &f.cache(),
    );
    let (ok, _) = f.try_run(&["install", "--force", "tool"], &f.cache());
    assert!(!ok);
    works(&f, "tool");
    assert!(view.join("lib/liblow.so.1").exists());
    assert!(view.join("bin/tool").exists());

    f.run(&["uninstall", "tool"], &f.cache());
    let (ok, _) = f.try_run(&["install", "tool"], &f.cache());
    assert!(!ok);
    assert!(!view.exists());
}

#[test]
fn a_failed_upgrade_does_not_spoil_the_rollback_to_that_version() {
    let f = Fixture::new();
    let publish = |version: &str, commands: &[&str]| {
        f.publish_version("tool", version, &["low"], commands);
        f.run(
            &["update", "--local", f.root.join("defs").to_str().unwrap()],
            &f.cache(),
        );
    };
    f.publish("low", &[], &[LIB]);
    f.fresh_machine();
    publish("1", &[TOOL]);
    f.run(&["install", "tool"], &f.cache());
    publish("2", &[TOOL]);
    f.run(&["upgrade", "tool"], &f.cache());
    f.run(&["rollback", "tool"], &f.cache());

    publish("2", &["exit 1"]);
    let (ok, _) = f.try_run(&["upgrade", "tool"], &f.cache());
    assert!(!ok);
    let view = f.prefix().join("views/tool-1");
    assert!(view.join("bin/tool").exists());
    if f.prefix().join("install/tool-2/bin/tool").exists() {
        f.run(&["rollback", "tool"], &f.cache());
        assert!(f.prefix().join("views/tool-2/lib/liblow.so.1").exists());
    }
}

#[test]
fn a_killed_forced_rebuild_is_undone_before_anything_else_is_built() {
    let f = Fixture::new();
    f.publish("tool", &[], &[TOOL]);
    f.publish(
        "app",
        &["tool"],
        &[
            "tool",
            "mkdir -p $TSI_INSTALL_DIR/lib && touch $TSI_INSTALL_DIR/lib/app",
        ],
    );
    f.fresh_machine();
    f.run(&["install", "tool"], &f.cache());
    let install = f.prefix().join("install");
    std::fs::rename(install.join("tool-1"), install.join(".tool-1.previous")).unwrap();
    std::fs::create_dir(install.join("tool-1")).unwrap();

    f.run(&["install", "app"], &f.cache());

    works(&f, "tool");
    assert!(!install.join(".tool-1.previous").exists());
}
