//! What a build sees of the prefix.
//!
//! Every package has a directory `<prefix>/views/<name>-<version>` of links to the
//! packages it declares and to what those need in turn. Its build searches there
//! instead of in the shared prefix, so it cannot pick up something that merely
//! happens to be installed. Programs record the path of their libraries, so the
//! directory stays as long as the package and follows its dependencies when they are
//! replaced.

use crate::core::bootstrap::BOOTSTRAP_PACKAGES;
use crate::core::database::{Database, InstalledPackage};
use crate::core::identity::TOOLCHAIN;
use crate::core::package::{parse_package_spec, Package};
use crate::ops::link::LINKED_DIRS;
use crate::platform;
use anyhow::{Context, Result};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

pub const VIEWS: &str = "views";

/// Installed compilers. They serve every build, declared or not: that is what
/// installing one on a system with an old compiler is for.
const COMPILERS: &str = ".compilers";
/// The programs that replace the system's in an isolated build.
const BOOTSTRAP: &str = ".bootstrap";
/// In a tool directory: the libraries its programs load.
const RUNTIME: &str = "runtime";
/// Marks a view that is being built against. It lacks the package's own files.
const BUILDING: &str = ".building";

pub fn dir(prefix: &Path, name: &str, version: &str) -> PathBuf {
    prefix.join(VIEWS).join(format!("{name}-{version}"))
}

/// Directories whose programs every build may use, first one first.
pub fn tools(prefix: &Path, isolated: bool) -> Vec<PathBuf> {
    let names: &[&str] = if isolated {
        &[COMPILERS, BOOTSTRAP]
    } else {
        &[COMPILERS]
    };
    names
        .iter()
        .map(|name| prefix.join(VIEWS).join(name))
        .filter(|dir| dir.is_dir())
        .collect()
}

/// Where the programs in the tool directory `tools` find libraries, for those that
/// do not record it themselves: a bootstrapped gcc does not.
pub fn runtime(tools: &Path) -> PathBuf {
    tools.join(RUNTIME)
}

/// Makes the view for building `pkg`. Its dependencies must be installed. A version
/// that is installed already gets its own files back from `refresh`, or from `repair`
/// if TSI is interrupted before.
pub fn create(prefix: &Path, pkg: &Package, db: &Database) -> Result<()> {
    refresh_tools(prefix, db)?;
    let specs: Vec<String> = pkg
        .dependencies
        .iter()
        .chain(&pkg.build_dependencies)
        .cloned()
        .collect();
    let sources = dependencies(&pkg.name, &specs, db);
    let view = dir(prefix, &pkg.name, &pkg.version);
    populate(&view, &sources, Some(BUILDING))
}

/// Brings the views up to date after `name` was installed, replaced or removed: its
/// own, which then contains the package itself, and those of everything built on it.
pub fn refresh(prefix: &Path, name: &str, db: &Database) -> Result<()> {
    if TOOLCHAIN.contains(&name) || BOOTSTRAP_PACKAGES.contains(&name) {
        refresh_tools(prefix, db)?;
    }
    for p in db.list() {
        if p.name == name || db.closure(p.dependencies.iter()).contains(name) {
            complete(prefix, p, db)?;
        }
    }
    Ok(())
}

/// Completes the views that an interrupted run left missing or without the package's
/// own files.
pub fn repair(prefix: &Path, db: &Database) -> Result<()> {
    for p in db.list() {
        let view = dir(prefix, &p.name, &p.version);
        if !view.is_dir() || view.join(BUILDING).exists() {
            complete(prefix, p, db)?;
        }
    }
    Ok(())
}

/// The view of an installed package: its own files and those of its dependencies.
fn complete(prefix: &Path, p: &InstalledPackage, db: &Database) -> Result<()> {
    let mut sources = vec![Source::all(&p.install_path)];
    sources.extend(dependencies(&p.name, &p.dependencies, db));
    populate(&dir(prefix, &p.name, &p.version), &sources, None)
}

/// Removes the view that belongs to `install_path`, the directory of one build.
pub fn remove(prefix: &Path, install_path: &Path) -> Result<()> {
    let Some(name) = install_path.file_name() else {
        return Ok(());
    };
    remove_dir(&prefix.join(VIEWS).join(name))
}

fn remove_dir(dir: &Path) -> Result<()> {
    match fs::remove_dir_all(dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("Remove {}", dir.display()))
        }
        _ => Ok(()),
    }
}

fn refresh_tools(prefix: &Path, db: &Database) -> Result<()> {
    for (view, names) in [(COMPILERS, &TOOLCHAIN[..]), (BOOTSTRAP, BOOTSTRAP_PACKAGES)] {
        let sources: Vec<Source> = names
            .iter()
            .filter_map(|name| db.get(name))
            .map(|p| Source {
                install_path: PathBuf::from(&p.install_path),
                // Programs only, except for the runtime (libstdc++) that whatever
                // gcc compiles is linked against.
                programs_only: p.name != "gcc",
            })
            .collect();
        let view = prefix.join(VIEWS).join(view);
        if sources.is_empty() {
            remove_dir(&view)?;
        } else {
            populate(&view, &sources, None)?;
            let all = names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
            let libs = directories(&dependencies("", &all, db), "lib");
            merge(&libs, &runtime(&view))?;
        }
    }
    Ok(())
}

struct Source {
    install_path: PathBuf,
    programs_only: bool,
}

impl Source {
    fn all(install_path: &str) -> Self {
        Self {
            install_path: PathBuf::from(install_path),
            programs_only: false,
        }
    }
}

/// What `specs` bring in: the packages named there first, in that order, because the
/// first package that has a file provides it.
fn dependencies(own_name: &str, specs: &[String], db: &Database) -> Vec<Source> {
    let mut names: Vec<String> = Vec::new();
    let direct = specs.iter().map(|spec| parse_package_spec(spec).0);
    for name in direct.chain(db.closure(specs.iter())) {
        if name != own_name && !names.contains(&name) {
            names.push(name);
        }
    }
    names
        .iter()
        .filter_map(|name| db.get(name))
        .map(|p| Source::all(&p.install_path))
        .collect()
}

/// The directories of `sources` that belong into `target` of a view.
fn directories(sources: &[Source], target: &str) -> Vec<PathBuf> {
    sources
        .iter()
        .filter(|s| target == "bin" || !s.programs_only)
        .flat_map(|s| {
            LINKED_DIRS
                .iter()
                .filter(|(_, to)| *to == target)
                .map(|(from, _)| s.install_path.join(from))
        })
        .filter(|dir| dir.is_dir())
        .collect()
}

/// Fills `view` with links to `sources` and an empty file `mark`. Made beside it and
/// renamed, so that an interrupted run leaves the old view or none, not half of one.
fn populate(view: &Path, sources: &[Source], mark: Option<&str>) -> Result<()> {
    let name = view
        .file_name()
        .context("View has no name")?
        .to_string_lossy();
    let staging = view.with_file_name(format!("{name}.tmp"));
    let replaced = view.with_file_name(format!("{name}.old"));
    remove_dir(&staging)?;
    remove_dir(&replaced)?;
    for target in ["bin", "lib", "include", "share"] {
        merge(&directories(sources, target), &staging.join(target))?;
    }
    if let Some(mark) = mark {
        fs::write(staging.join(mark), "").context("Mark the view")?;
    }
    if view.exists() {
        fs::rename(view, &replaced).with_context(|| format!("Replace {}", view.display()))?;
    }
    fs::rename(&staging, view).with_context(|| format!("Create {}", view.display()))?;
    remove_dir(&replaced)
}

/// One directory with the content of all `sources`. A subdirectory that only one of
/// them has is linked as a whole: the headers of boost are one link, not 15,000.
fn merge(sources: &[PathBuf], target: &Path) -> Result<()> {
    fs::create_dir_all(target).with_context(|| format!("Create {}", target.display()))?;
    let mut entries: BTreeMap<OsString, Vec<PathBuf>> = BTreeMap::new();
    for source in sources {
        for entry in fs::read_dir(source).with_context(|| format!("Read {}", source.display()))? {
            let entry = entry?;
            entries
                .entry(entry.file_name())
                .or_default()
                .push(entry.path());
        }
    }
    for (name, paths) in entries {
        let target = target.join(name);
        if !paths[0].is_dir() {
            platform::create_symlink(&paths[0], &target)?;
            continue;
        }
        let dirs: Vec<PathBuf> = paths.into_iter().filter(|p| p.is_dir()).collect();
        if let [only] = &dirs[..] {
            platform::create_dir_symlink(only, &target)?;
        } else {
            merge(&dirs, &target)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Prefix {
        temp: tempfile::TempDir,
        db: Database,
    }

    impl Prefix {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let db = Database::new(&temp.path().join("db")).unwrap();
            Self { temp, db }
        }

        fn path(&self) -> &Path {
            self.temp.path()
        }

        fn install(&mut self, name: &str, version: &str, deps: &[&str], files: &[&str]) {
            let dir = self.path().join(format!("install/{name}-{version}"));
            for file in files {
                let file = dir.join(file);
                fs::create_dir_all(file.parent().unwrap()).unwrap();
                fs::write(file, format!("{name} {version}")).unwrap();
            }
            let deps: Vec<String> = deps.iter().map(|d| d.to_string()).collect();
            self.db.add(name, version, &dir, &deps).unwrap();
        }

        fn create(&self, name: &str, deps: &[&str]) {
            let def = serde_json::json!({
                "name": name, "version": "1", "dependencies": deps,
                "source": { "type": "local", "path": "/x" },
            });
            let pkg = crate::core::package::parse_package_file(&def.to_string())
                .unwrap()
                .remove(0);
            create(self.path(), &pkg, &self.db).unwrap();
        }

        fn read(&self, file: &str) -> Option<String> {
            fs::read_to_string(self.path().join(VIEWS).join(file)).ok()
        }
    }

    #[test]
    fn a_view_holds_the_declared_packages_and_what_they_need() {
        let mut p = Prefix::new();
        p.install("zlib", "1", &[], &["lib/libz.so", "lib/pkgconfig/z.pc"]);
        p.install(
            "png",
            "1",
            &["zlib"],
            &["lib64/libpng.so", "lib64/pkgconfig/png.pc"],
        );
        p.install("uuid", "1", &[], &["include/uuid/uuid.h", "bin/uuidgen"]);
        p.create("app", &["png"]);

        for file in ["libz.so", "libpng.so", "pkgconfig/z.pc", "pkgconfig/png.pc"] {
            assert!(p.read(&format!("app-1/lib/{file}")).is_some(), "{file}");
        }
        assert_eq!(p.read("app-1/include/uuid/uuid.h"), None);
        assert_eq!(p.read("app-1/bin/uuidgen"), None);
    }

    #[test]
    fn a_directory_of_one_package_is_one_link_and_shared_ones_are_merged() {
        let mut p = Prefix::new();
        p.install("a", "1", &[], &["include/a/a.h", "share/man/man1/a.1"]);
        p.install("b", "1", &[], &["share/man/man1/b.1", "share/man/man3/b.3"]);
        p.create("app", &["b", "a"]);

        let view = p.path().join("views/app-1");
        assert!(view.join("include/a").is_symlink());
        assert!(!view.join("share/man/man1").is_symlink());
        assert!(view.join("share/man/man3").is_symlink());
        assert_eq!(p.read("app-1/share/man/man1/a.1").unwrap(), "a 1");
        assert_eq!(p.read("app-1/share/man/man1/b.1").unwrap(), "b 1");
    }

    #[test]
    fn the_first_declared_package_provides_a_file_that_several_have() {
        let mut p = Prefix::new();
        p.install("a", "1", &[], &["bin/tool"]);
        p.install("b", "1", &[], &["bin/tool"]);
        p.create("app", &["b", "a"]);
        assert_eq!(p.read("app-1/bin/tool").unwrap(), "b 1");
    }

    #[test]
    fn views_follow_a_replaced_dependency() {
        let mut p = Prefix::new();
        p.install("zlib", "1", &[], &["lib/libz.so"]);
        p.install("png", "1", &["zlib"], &["lib/libpng.so"]);
        p.create("app", &["png"]);
        p.install("app", "1", &["png"], &["lib/libapp.so"]);
        refresh(p.path(), "app", &p.db).unwrap();
        // Programs of a package find its own libraries through the view as well.
        assert_eq!(p.read("app-1/lib/libapp.so").unwrap(), "app 1");

        p.install("zlib", "2", &[], &["lib/libz.so"]);
        refresh(p.path(), "zlib", &p.db).unwrap();
        assert_eq!(p.read("app-1/lib/libz.so").unwrap(), "zlib 2");
        p.db.remove("zlib").unwrap();
        refresh(p.path(), "zlib", &p.db).unwrap();
        assert_eq!(p.read("app-1/lib/libz.so"), None);
        assert!(p.read("app-1/lib/libpng.so").is_some());

        remove(p.path(), &p.path().join("install/app-1")).unwrap();
        assert!(!p.path().join("views/app-1").exists());
        remove(p.path(), &p.path().join("install/app-1")).unwrap();
    }

    #[test]
    fn an_interrupted_run_is_repaired() {
        let mut p = Prefix::new();
        p.install("zlib", "1", &[], &["lib/libz.so"]);
        p.install("app", "1", &["zlib"], &["lib/libapp.so"]);
        // Interrupted while app is built again.
        p.create("app", &["zlib"]);
        assert_eq!(p.read("app-1/lib/libapp.so"), None);
        repair(p.path(), &p.db).unwrap();
        assert!(p.read("app-1/lib/libapp.so").is_some());
        assert!(p.read("app-1/lib/libz.so").is_some());
        // Interrupted while a view is replaced.
        fs::remove_dir_all(p.path().join("views/app-1")).unwrap();
        repair(p.path(), &p.db).unwrap();
        assert!(p.read("app-1/lib/libapp.so").is_some());
    }

    #[test]
    fn compilers_serve_every_build_but_their_libraries_do_not() {
        let mut p = Prefix::new();
        p.create("app", &[]);
        assert!(tools(p.path(), true).is_empty());

        p.install("llvm", "1", &[], &["bin/opt", "lib/libLLVM.so"]);
        p.install("mpfr", "1", &[], &["lib/libmpfr.so"]);
        p.install("gcc", "1", &["mpfr"], &["bin/gcc", "lib64/libstdc++.so"]);
        p.install("sed", "1", &[], &["bin/sed"]);
        p.create("app", &[]);
        assert!(p.read(".compilers/bin/opt").is_some());
        assert!(p.read(".compilers/bin/gcc").is_some());
        assert!(p.read(".compilers/lib/libstdc++.so").is_some());
        assert_eq!(p.read(".compilers/lib/libLLVM.so"), None);
        assert_eq!(p.read(".compilers/lib/libmpfr.so"), None);
        assert!(p.read(".compilers/runtime/libmpfr.so").is_some());
        assert_eq!(p.read(".compilers/bin/sed"), None);
        assert!(p.read(".bootstrap/bin/sed").is_some());
        assert_eq!(tools(p.path(), false).len(), 1);
        assert_eq!(tools(p.path(), true).len(), 2);
        assert_eq!(p.read("app-1/bin/gcc"), None);
    }
}
