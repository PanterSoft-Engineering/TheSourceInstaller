//! Build identity: one hash over everything that decides what a build produces.
//!
//! `name-version` does not identify a build: the same version built with other
//! flags, another compiler or another OpenSSL is a different result. Two builds
//! with the same identity are interchangeable, which is what the build cache
//! relies on. The hash covers the definition, the source checksum, the patches,
//! the identities of all dependencies, the prefix, the platform and the compiler.

use crate::core::database::Database;
use crate::core::package::{parse_package_spec, Package};
use crate::util::sha256;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::Path;
use std::process::Command;
use std::sync::OnceLock;

/// Raise this when `ops/build.rs` changes what a build produces (default flags,
/// environment, build steps). Older cache entries then no longer match.
pub(crate) const RECIPE: u32 = 3;

/// Variables of the user's environment that change what a build produces. TSI
/// passes them on, so a build made with them must not pass for one without.
/// CPPFLAGS, LDFLAGS and the search paths TSI sets itself are not among them.
const INHERITED: [&str; 67] = [
    "AR",
    "AS",
    "CARGO_ENCODED_RUSTFLAGS",
    "CC",
    "CC_LD",
    "CFLAGS",
    "CGO_CFLAGS",
    "CGO_CPPFLAGS",
    "CGO_CXXFLAGS",
    "CGO_ENABLED",
    "CGO_LDFLAGS",
    "COMPILER_PATH",
    "CONFIG_SITE",
    "CPATH",
    "CPLUS_INCLUDE_PATH",
    "CPP",
    "CXX",
    "CXXCPP",
    "CXXFLAGS",
    "CXX_LD",
    "C_INCLUDE_PATH",
    "F77",
    "F90",
    "F90FLAGS",
    "FC",
    "FCFLAGS",
    "FFLAGS",
    "GCC_EXEC_PREFIX",
    "GO386",
    "GNUMAKEFLAGS",
    "GOAMD64",
    "GOARCH",
    "GOARM",
    "GOARM64",
    "GOEXPERIMENT",
    "GOFLAGS",
    "GOMIPS",
    "GOMIPS64",
    "GOOS",
    "GOPPC64",
    "GORISCV64",
    "LD",
    "LDLIBS",
    "LD_RUN_PATH",
    "LIBRARY_PATH",
    "LIBS",
    "MACOSX_DEPLOYMENT_TARGET",
    "MAKEFILES",
    "MAKEFLAGS",
    "NM",
    "OBJC",
    "OBJCFLAGS",
    "OBJCXX",
    "OBJCXXFLAGS",
    "OBJC_INCLUDE_PATH",
    "PERL5LIB",
    "PERL_MM_OPT",
    "PKG_CONFIG",
    "PKG_CONFIG_LIBDIR",
    "PKG_CONFIG_SYSROOT_DIR",
    "PYTHONPATH",
    "RANLIB",
    "RUSTC",
    "RUSTFLAGS",
    "SDKROOT",
    "SOURCE_DATE_EPOCH",
    "STRIP",
];

/// Packages that replace the system's compiler once they are installed, because
/// the prefix comes first in a build's PATH, without anybody declaring them.
pub(crate) const TOOLCHAIN: [&str; 4] = ["binutils", "clang", "gcc", "llvm"];

#[derive(Debug, Clone)]
pub struct Identity {
    pub hash: String,
    /// What went into the hash, kept beside a cached build to explain a miss.
    pub inputs: Value,
}

/// The identity `pkg` gets when it is built now, or the reason it has none.
/// `env` is the environment its build commands run with.
///
/// Its dependencies must be installed already. A package without an identity
/// passes that on: what is built against it cannot be identified either.
pub fn of(
    pkg: &Package,
    db: &Database,
    prefix: &Path,
    isolated: bool,
    env: &[(String, String)],
) -> Result<Identity, String> {
    compute(pkg, db, prefix, isolated, &host(pkg, env)?)
}

fn compute(
    pkg: &Package,
    db: &Database,
    prefix: &Path,
    isolated: bool,
    host: &Value,
) -> Result<Identity, String> {
    // Not only the direct ones: curl keeps the identity it was built with when the
    // openssl below it is replaced, but a program built now links the new openssl.
    let mut deps = Vec::new();
    let direct = || pkg.dependencies.iter().chain(&pkg.build_dependencies);
    if let Some(name) = direct()
        .map(|spec| parse_package_spec(spec).0)
        .find(|name| !db.is_installed(name))
    {
        return Err(format!("its dependency {name} is not installed"));
    }
    for name in db.closure(direct()) {
        let id = match db.get(&name) {
            // A build dependency of a dependency may have been uninstalled since.
            None => "absent".to_string(),
            Some(p) => p
                .build_id
                .clone()
                .ok_or_else(|| format!("its dependency {name} has no build identity"))?,
        };
        deps.push(format!("{name}={id}"));
    }
    let toolchain: Vec<String> = TOOLCHAIN
        .iter()
        .filter(|name| **name != pkg.name)
        .filter_map(|name| db.get(name))
        .map(|p| match &p.build_id {
            Some(id) => Ok(format!("{}={id}", p.name)),
            None => Err(format!("the installed {} has no build identity", p.name)),
        })
        .collect::<Result<_, _>>()?;

    let inputs = json!({
        "recipe": RECIPE,
        "name": pkg.name,
        "version": pkg.version,
        "source": source(pkg)?,
        "source_dir": pkg.source_dir,
        "patches": patches(pkg, prefix),
        "build_system": pkg.build_system,
        "configure_args": pkg.configure_args,
        "cmake_args": pkg.cmake_args,
        "meson_args": pkg.meson_args,
        "make_args": pkg.make_args,
        "build_commands": pkg.build_commands,
        // Through a sorted map: the order of a HashMap changes from run to run.
        "env": pkg.env.iter().collect::<BTreeMap<_, _>>(),
        "dependencies": deps,
        // In the order of the definition: the first one wins where two provide a file.
        "dependency_order": [pkg.dependencies, pkg.build_dependencies],
        "toolchain": toolchain,
        "prefix": prefix.to_string_lossy(),
        "isolated": isolated,
        "host": host,
    });
    Ok(Identity {
        hash: sha256::sha256_hex(inputs.to_string().as_bytes()),
        inputs,
    })
}

/// What pins the source. A branch or tag can point at something else tomorrow.
fn source(pkg: &Package) -> Result<String, String> {
    let s = &pkg.source;
    if pkg.build_system == "meta" {
        return Ok("none".into());
    }
    match (s.source_type.as_str(), &s.sha256, &s.commit) {
        ("tarball" | "zip", Some(sum), _) => Ok(format!("sha256:{}", sum.to_lowercase())),
        ("git", _, Some(commit)) => Ok(format!("git:{commit}")),
        _ => Err("its source has no checksum or commit".into()),
    }
}

/// Name and content of each patch. One that is not found here ships inside the
/// source tree, whose checksum already covers it.
pub fn patches(pkg: &Package, prefix: &Path) -> Vec<String> {
    pkg.patches
        .iter()
        .map(|p| {
            // `join` keeps an absolute path as it is.
            let file = prefix.join("patches").join(p);
            format!("{p}:{}", sha256::sha256_file(&file).unwrap_or_default())
        })
        .collect()
}

/// Platform, system libraries, compiler and the user's build variables.
fn host(pkg: &Package, env: &[(String, String)]) -> Result<Value, String> {
    static SYSTEM: OnceLock<String> = OnceLock::new();
    let system = SYSTEM.get_or_init(|| {
        if cfg!(target_os = "macos") {
            output("xcrun --show-sdk-version; sw_vers -productVersion", &[])
        } else {
            // musl's ldd prints its version on stderr and fails.
            output("ldd --version 2>&1 | head -n 2", &[])
        }
    });
    // Asked with the build's own PATH and CC. Not only cc: autoconf prefers gcc,
    // other build systems clang.
    let compilers = ["${CC:-cc}", "${CXX:-c++}", "gcc", "g++", "clang"]
        .map(|name| output(&format!("{name} --version"), env));
    if compilers.iter().all(String::is_empty) {
        return Err("no compiler was found to identify it by".into());
    }
    Ok(json!({
        "os": crate::platform::os_name(),
        "arch": crate::platform::arch_name(),
        "system": system,
        "compilers": compilers,
        "special_compilers": special_compilers(pkg, env),
        "env": inherited(std::env::vars_os()),
    }))
}

/// Versions of the other compilers the definition mentions. Only those: with every
/// compiler of the machine, a new Rust would end the sharing of C builds.
fn special_compilers(pkg: &Package, env: &[(String, String)]) -> Vec<String> {
    let text = [
        &pkg.build_commands,
        &pkg.configure_args,
        &pkg.cmake_args,
        &pkg.meson_args,
        &pkg.make_args,
    ]
    .into_iter()
    .flatten()
    .map(|arg| arg.to_lowercase())
    .collect::<Vec<_>>()
    .join(" ");
    let words: Vec<&str> = text.split(|c: char| !c.is_alphanumeric()).collect();
    [
        (&["cargo", "rustc"][..], "${RUSTC:-rustc} --version"),
        (&["go"], "go version"),
        (&["fortran", "gfortran"], "${FC:-gfortran} --version"),
    ]
    .iter()
    .filter(|(names, _)| names.iter().any(|n| words.contains(n)))
    .map(|(_, command)| output(command, env))
    .collect()
}

/// What `make` is told by its variable, without the flags that say how many jobs run
/// at once and what is printed. A `make` that calls TSI puts a new name for its job
/// server there on every run.
fn make_flags(value: &str) -> String {
    let is_number = |n: &str| n.chars().all(|c| c.is_ascii_digit() || c == '.');
    let irrelevant = |flag: &&str| {
        ["w", "-w", "--print-directory", "--no-print-directory"].contains(flag)
            || flag.starts_with("--jobserver-")
            || ["-j", "--jobs=", "-l", "--load-average="]
                .iter()
                .any(|p| flag.strip_prefix(p).is_some_and(is_number))
    };
    let kept: Vec<&str> = value
        .split_whitespace()
        .filter(|f| !irrelevant(f))
        .collect();
    kept.join(" ")
}

/// Families of build settings. Not all of `CARGO_`: that has access tokens too, and
/// what counts here is written into the cache.
fn is_build_family(name: &str) -> bool {
    const PLACE_OR_SPEED: [&str; 4] = [
        "CMAKE_PREFIX_PATH",
        "CMAKE_BUILD_PARALLEL_LEVEL",
        "CARGO_BUILD_JOBS",
        "CARGO_BUILD_TARGET_DIR",
    ];
    !PLACE_OR_SPEED.contains(&name)
        && (["CMAKE_", "CARGO_PROFILE_", "CARGO_BUILD_"]
            .iter()
            .any(|family| name.starts_with(family))
            // CARGO_TARGET_<platform>_RUSTFLAGS or _LINKER, not CARGO_TARGET_DIR.
            || (name.starts_with("CARGO_TARGET_") && name != "CARGO_TARGET_DIR")
            // Results of configure checks: ac_cv_, lt_cv_, gl_cv_.
            || name.contains("_cv_"))
}

fn inherited(vars: impl Iterator<Item = (OsString, OsString)>) -> BTreeMap<String, String> {
    vars.map(|(k, v)| {
        (
            k.to_string_lossy().into_owned(),
            v.to_string_lossy().into_owned(),
        )
    })
    .filter(|(k, _)| INHERITED.contains(&k.as_str()) || is_build_family(k))
    .map(|(k, v)| {
        let v = if k.ends_with("MAKEFLAGS") {
            make_flags(&v)
        } else {
            v
        };
        (k, v)
    })
    .filter(|(_, v)| !v.is_empty())
    .collect()
}

fn output(command: &str, env: &[(String, String)]) -> String {
    let mut cmd = if cfg!(windows) {
        let mut c = Command::new("cmd");
        c.args([
            "/C",
            &command
                .replace("${CC:-cc}", "cc")
                .replace("${CXX:-c++}", "c++"),
        ]);
        c
    } else {
        let mut c = Command::new("/bin/sh");
        c.args(["-c", command]);
        c
    };
    cmd.envs(env.iter().map(|(k, v)| (k, v)))
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::package::parse_package_file;

    fn pkg(extra: &str) -> Package {
        parse_package_file(&format!(
            r#"{{"name":"app","version":"1.0","build_system":"make",
                "source":{{"type":"tarball","url":"https://a/app-1.0.tar.gz","sha256":"AB"}}{extra}}}"#
        ))
        .unwrap()[0]
            .clone()
    }

    fn hash(p: &Package, db: &Database, prefix: &Path) -> String {
        compute(p, db, prefix, false, &json!("host")).unwrap().hash
    }

    #[test]
    fn the_same_build_has_the_same_identity() {
        let t = tempfile::tempdir().unwrap();
        let db = Database::new(t.path()).unwrap();
        // Several keys: a HashMap order must not leak into the hash.
        let e = r#","env":{"A":"1","B":"2","C":"3","D":"4","E":"5"}"#;
        assert_eq!(hash(&pkg(e), &db, t.path()), hash(&pkg(e), &db, t.path()));
        // Where the archive comes from does not matter, its checksum does.
        let mut other_host = pkg("");
        other_host.source.url = Some("https://b/app-1.0.tar.gz".into());
        assert_eq!(
            hash(&pkg(""), &db, t.path()),
            hash(&other_host, &db, t.path())
        );
    }

    #[test]
    fn everything_that_changes_the_result_changes_the_identity() {
        let t = tempfile::tempdir().unwrap();
        let db = Database::new(t.path()).unwrap();
        let base = hash(&pkg(""), &db, t.path());
        for extra in [
            r#","make_args":["X=1"]"#,
            r#","configure_args":["--x"]"#,
            r#","env":{"CFLAGS":"-O3"}"#,
            r#","build_commands":["make"]"#,
            r#","patches":["a.patch"]"#,
        ] {
            assert_ne!(base, hash(&pkg(extra), &db, t.path()), "{extra}");
        }
        assert_ne!(base, hash(&pkg(""), &db, Path::new("/elsewhere")));
        let other = compute(&pkg(""), &db, t.path(), false, &json!("newer compiler"));
        assert_ne!(base, other.unwrap().hash);
    }

    #[test]
    fn a_changed_patch_changes_the_identity() {
        let t = tempfile::tempdir().unwrap();
        let db = Database::new(t.path()).unwrap();
        let p = pkg(r#","patches":["a.patch"]"#);
        std::fs::create_dir(t.path().join("patches")).unwrap();
        std::fs::write(t.path().join("patches/a.patch"), "one").unwrap();
        let one = hash(&p, &db, t.path());
        std::fs::write(t.path().join("patches/a.patch"), "two").unwrap();
        assert_ne!(one, hash(&p, &db, t.path()));
    }

    #[test]
    fn the_order_of_the_dependencies_changes_the_identity() {
        let t = tempfile::tempdir().unwrap();
        let mut db = Database::new(t.path()).unwrap();
        for name in ["a", "b"] {
            db.add(name, "1", t.path(), &[]).unwrap();
            db.set_build_id(name, Some(name.into())).unwrap();
        }
        assert_ne!(
            hash(&pkg(r#","dependencies":["a","b"]"#), &db, t.path()),
            hash(&pkg(r#","dependencies":["b","a"]"#), &db, t.path())
        );
    }

    #[test]
    fn dependencies_pass_their_identity_on() {
        let t = tempfile::tempdir().unwrap();
        let mut db = Database::new(t.path()).unwrap();
        let p = pkg(r#","dependencies":["zlib"]"#);
        let missing = compute(&p, &db, t.path(), false, &json!("host")).unwrap_err();
        assert!(missing.contains("zlib"), "{missing}");

        db.add("zlib", "1.3", t.path(), &[]).unwrap();
        db.set_build_id("zlib", Some("one".into())).unwrap();
        let one = hash(&p, &db, t.path());
        db.set_build_id("zlib", Some("two".into())).unwrap();
        assert_ne!(one, hash(&p, &db, t.path()));
    }

    #[test]
    fn a_source_that_can_change_has_no_identity() {
        let t = tempfile::tempdir().unwrap();
        let db = Database::new(t.path()).unwrap();
        let mut p = pkg("");
        p.source.sha256 = None;
        assert!(of(&p, &db, t.path(), false, &[]).is_err());
        p.source.source_type = "git".into();
        p.source.tag = Some("v1.0".into());
        assert!(of(&p, &db, t.path(), false, &[]).is_err());
        p.source.commit = Some("abc123".into());
        assert!(of(&p, &db, t.path(), false, &[]).is_ok());
    }

    #[test]
    fn a_replaced_indirect_dependency_changes_the_identity() {
        let t = tempfile::tempdir().unwrap();
        let mut db = Database::new(t.path()).unwrap();
        db.add("ssl", "1", t.path(), &[]).unwrap();
        db.set_build_id("ssl", Some("one".into())).unwrap();
        db.add("curl", "8", t.path(), &["ssl".into()]).unwrap();
        db.set_build_id("curl", Some("curl".into())).unwrap();
        let p = pkg(r#","dependencies":["curl"]"#);
        let one = hash(&p, &db, t.path());
        db.set_build_id("ssl", Some("two".into())).unwrap();
        assert_ne!(one, hash(&p, &db, t.path()));
    }

    #[test]
    fn an_installed_compiler_changes_the_identity() {
        let t = tempfile::tempdir().unwrap();
        let mut db = Database::new(t.path()).unwrap();
        let one = hash(&pkg(""), &db, t.path());
        db.add("gcc", "14", t.path(), &[]).unwrap();
        // Name and version do not tell how this gcc was built.
        let unknown = compute(&pkg(""), &db, t.path(), false, &json!("host")).unwrap_err();
        assert!(unknown.contains("gcc"), "{unknown}");
        db.set_build_id("gcc", Some("one".into())).unwrap();
        assert_ne!(one, hash(&pkg(""), &db, t.path()));
    }

    #[test]
    fn build_variables_of_the_user_count_and_others_do_not() {
        let vars = [
            "CPATH",
            "CMAKE_GENERATOR",
            "CMAKE_PREFIX_PATH",
            "HOME",
            "GOAMD64",
            "GOPROXY",
            "gl_cv_func_x",
            "CARGO_REGISTRY_TOKEN",
            "CARGO_TARGET_DIR",
            "CARGO_BUILD_JOBS",
            "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS",
            "CARGO_PROFILE_RELEASE_LTO",
        ];
        let seen = inherited(vars.iter().map(|k| (k.into(), "x".into())));
        assert_eq!(
            seen.into_keys().collect::<Vec<_>>(),
            [
                "CARGO_PROFILE_RELEASE_LTO",
                "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS",
                "CMAKE_GENERATOR",
                "CPATH",
                "GOAMD64",
                "gl_cv_func_x",
            ]
        );
    }

    #[test]
    fn the_number_of_jobs_does_not_change_the_identity() {
        let kept = |k: &str, v: &str| !inherited([(k.into(), v.into())].into_iter()).is_empty();
        assert!(!kept("CMAKE_BUILD_PARALLEL_LEVEL", "3"));
        assert!(!kept("MAKEFLAGS", "-j8 -l4.5"));
        assert!(kept("MAKEFLAGS", "-j8 CFLAGS=-O0"));
        assert!(kept("MAKEFLAGS", "-e"));
        assert!(kept("GNUMAKEFLAGS", "CFLAGS=-O0"));
        // Set by a parallel make that calls TSI.
        assert!(!kept(
            "MAKEFLAGS",
            " -j8 --jobserver-auth=fifo:/tmp/GMfifo1234"
        ));
        assert!(!kept("MAKEFLAGS", "w -j8 --jobserver-auth=3,4"));
    }

    #[cfg(unix)]
    #[test]
    fn other_compilers_count_where_the_definition_uses_them() {
        let env = [("RUSTC".to_string(), "echo special".to_string())];
        let cargo = pkg(r#","build_commands":["cargo build --release"]"#);
        assert_eq!(special_compilers(&cargo, &env), ["special --version"]);
        assert!(special_compilers(&pkg(""), &env).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn the_compiler_is_asked_with_the_environment_of_the_build() {
        let env = [("CC".to_string(), "echo special".to_string())];
        assert_eq!(
            host(&pkg(""), &env).unwrap()["compilers"][0],
            "special --version"
        );
        let nowhere = [("PATH".to_string(), "/nonexistent".to_string())];
        assert!(host(&pkg(""), &nowhere)
            .unwrap_err()
            .contains("no compiler"));
    }
}
