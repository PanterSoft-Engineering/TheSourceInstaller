//! The build cache: finished builds in a directory, found by build identity.
//!
//! Point several machines, users or CI jobs at one directory and each package
//! is compiled once. The prefix is part of the identity, because builds contain
//! absolute paths, so sharing works between installations at the same path.
//!
//! The checksum stored beside a build catches damage, not tampering: whoever can
//! write to the directory decides what gets installed from it.

use crate::core::database::Database;
use crate::core::identity::{Identity, TOOLCHAIN};
use crate::core::package::Package;
use crate::ops::view;
use crate::util::{needed::needed_libraries, sha256};
use anyhow::{bail, Context, Result};
use flate2::{read::GzDecoder, write::GzEncoder, Compression};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

/// Directory level for the entry format, so a new format does not misread old entries.
const FORMAT: &str = "v1";
const ARCHIVE: &str = "files.tar.gz";
const MANIFEST: &str = "manifest.json";

pub struct Cache {
    dir: PathBuf,
}

#[derive(Serialize, Deserialize)]
struct Manifest {
    name: String,
    version: String,
    identity: String,
    archive_sha256: String,
    tsi_version: String,
    /// The inputs of the identity: compare two of them to see why a build was not found.
    inputs: serde_json::Value,
}

impl Cache {
    pub fn new(dir: &Path) -> Self {
        Self {
            dir: dir.join(FORMAT),
        }
    }

    fn entry(&self, pkg: &Package, hash: &str) -> PathBuf {
        self.dir
            .join(format!("{}-{}-{}", pkg.name, pkg.version, hash))
    }

    /// Puts the cached build of `pkg` into `install_dir`. `Ok(false)` when there is none.
    /// `install_dir` is only touched once the complete build has been unpacked.
    pub fn restore(&self, pkg: &Package, id: &Identity, install_dir: &Path) -> Result<bool> {
        let entry = self.entry(pkg, &id.hash);
        let manifest = match fs::read_to_string(entry.join(MANIFEST)) {
            Ok(m) => m,
            Err(_) if !entry.exists() => return Ok(false),
            Err(e) => return Err(e).context("Read cache manifest"),
        };
        let manifest: Manifest = serde_json::from_str(&manifest).context("Parse cache manifest")?;
        let archive = entry.join(ARCHIVE);
        let actual = sha256::sha256_file(&archive).context("Read cached build")?;
        if manifest.identity != id.hash || manifest.archive_sha256 != actual {
            bail!("{} is damaged", entry.display());
        }

        let parent = install_dir.parent().context("Install dir has no parent")?;
        fs::create_dir_all(parent)?;
        let staging = Staging::new(parent, install_dir)?;
        let mut tar = tar::Archive::new(GzDecoder::new(fs::File::open(&archive)?));
        // Also setuid and the like, which unpacking drops otherwise.
        tar.set_preserve_permissions(true);
        tar.unpack(&staging.0).context("Unpack cached build")?;
        if install_dir.exists() {
            fs::remove_dir_all(install_dir).context("Clean stale install dir")?;
        }
        fs::rename(&staging.0, install_dir).context("Move cached build into place")?;
        Ok(true)
    }

    /// Adds a finished build. `replace` overwrites an existing entry, as a forced rebuild wants.
    pub fn store(
        &self,
        pkg: &Package,
        id: &Identity,
        install_dir: &Path,
        replace: bool,
    ) -> Result<()> {
        let entry = self.entry(pkg, &id.hash);
        if entry.exists() && !replace {
            return Ok(());
        }
        // Built beside the final place and renamed, so a reader or an interrupted
        // write never leaves half an entry under the real name.
        let staging = Staging::new(&self.dir, &entry)?;
        match fs::create_dir_all(&staging.0) {
            // Read access only, as recommended for everyone except CI.
            Err(e) if read_only(&e) => {
                log::info!("{} is read-only, not adding builds", self.dir.display());
                return Ok(());
            }
            other => other.context("Create cache dir")?,
        }
        let archive = staging.0.join(ARCHIVE);
        let gz = GzEncoder::new(fs::File::create(&archive)?, Compression::fast());
        let mut tar = tar::Builder::new(gz);
        tar.follow_symlinks(false);
        tar.append_dir_all(".", install_dir)
            .context("Pack build for the cache")?;
        tar.into_inner()?.finish()?.sync_all()?;
        let manifest = Manifest {
            name: pkg.name.clone(),
            version: pkg.version.clone(),
            identity: id.hash.clone(),
            archive_sha256: sha256::sha256_file(&archive)?,
            tsi_version: env!("CARGO_PKG_VERSION").to_string(),
            inputs: id.inputs.clone(),
        };
        fs::write(
            staging.0.join(MANIFEST),
            serde_json::to_string_pretty(&manifest)?,
        )?;
        if entry.exists() {
            fs::remove_dir_all(&entry).context("Replace cache entry")?;
        }
        match fs::rename(&staging.0, &entry) {
            // Another machine stored the same build meanwhile; either copy will do.
            Err(_) if entry.exists() => Ok(()),
            other => other.context("Commit cache entry"),
        }
    }
}

fn read_only(e: &std::io::Error) -> bool {
    use std::io::ErrorKind::{PermissionDenied, ReadOnlyFilesystem};
    matches!(e.kind(), PermissionDenied | ReadOnlyFilesystem)
}

/// Longer than packing or unpacking any build takes.
const ABANDONED: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

/// A temporary sibling directory, removed on every way out unless it was renamed.
struct Staging(PathBuf);

impl Staging {
    fn new(parent: &Path, target: &Path) -> Result<Self> {
        let name = target.file_name().context("Target has no name")?;
        remove_abandoned(parent);
        // The time keeps machines that share a network folder apart; process ids repeat.
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        Ok(Self(parent.join(format!(
            ".{}.{}.{nanos}.tmp",
            name.to_string_lossy(),
            std::process::id()
        ))))
    }
}

/// Removes staging directories of runs that were killed before they could clean up.
fn remove_abandoned(parent: &Path) {
    for entry in fs::read_dir(parent).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let old = || {
            let changed = entry.metadata().and_then(|m| m.modified()).ok()?;
            Some(changed.elapsed().ok()? > ABANDONED)
        };
        if name.starts_with('.') && name.ends_with(".tmp") && old().unwrap_or(false) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Why this build may not run on a machine that restores it, or None.
///
/// Builds search only their view, but a configure script also finds what is installed
/// on the machine, and a definition can name a fixed path. Such a build runs here, but
/// where it is restored the library is missing.
pub fn foreign_libraries(pkg: &Package, install_dir: &Path, db: &Database) -> Option<String> {
    let mut declared = db.closure(pkg.dependencies.iter().chain(&pkg.build_dependencies));
    declared.insert(pkg.name.clone());
    // The runtime of a compiler installed by TSI. Nobody declares it, but the
    // identity covers it: a build is only restored where the same one is installed.
    declared.extend(TOOLCHAIN.map(String::from));

    let own: HashSet<String> = WalkDir::new(install_dir)
        .into_iter()
        .flatten()
        .map(|f| f.file_name().to_string_lossy().into_owned())
        .filter(|n| is_library_name(n))
        .collect();
    let mut provided = Provided {
        names: own.clone(),
        dirs: vec![install_dir.to_path_buf()],
    };
    // What a declared package brings along is not a sign of another one that has a
    // library of the same name.
    let mut accounted = own;
    let mut undeclared: Vec<(String, HashSet<String>)> = Vec::new();
    for p in db.list() {
        let dir = Path::new(&p.install_path);
        if declared.contains(&p.name) {
            provided.names.extend(nested_libraries(dir));
            provided.dirs.push(dir.to_path_buf());
            accounted.extend(libraries(dir));
        } else {
            undeclared.push((p.name.clone(), libraries(dir)));
        }
    }
    for (_, libs) in &mut undeclared {
        libs.retain(|l| !accounted.contains(l));
    }
    if let Some(install) = install_dir.parent() {
        provided.dirs.push(install.join("lib"));
        // Some libraries record their place in the view of their package.
        let views = install.with_file_name(view::VIEWS);
        let names: Vec<_> = provided.dirs.iter().filter_map(|d| d.file_name()).collect();
        let views: Vec<_> = names.into_iter().map(|name| views.join(name)).collect();
        provided.dirs.extend(views);
    }

    let (mut packages, mut host) = (Vec::new(), BTreeSet::new());
    for file in WalkDir::new(install_dir).into_iter().flatten() {
        if !file.file_type().is_file() {
            continue;
        }
        let Some(data) = read_native(file.path()) else {
            continue;
        };
        host.extend(
            needed_libraries(&data)
                .into_iter()
                .filter(|lib| !provided.has(lib)),
        );
        // Not only the link entries: a program can also load a library by name.
        // A name that appears for another reason keeps a build out of the cache,
        // which is the safe mistake.
        let names = library_names(&data);
        undeclared.retain(|(name, libs)| {
            let hit = libs.iter().any(|l| names.contains(l.as_str()));
            if hit {
                packages.push(name.clone());
            }
            !hit
        });
    }
    packages.sort();
    if !packages.is_empty() {
        return Some(format!(
            "it uses libraries of packages it does not declare: {}",
            packages.join(", ")
        ));
    }
    (!host.is_empty()).then(|| {
        let host: Vec<String> = host.into_iter().collect();
        format!(
            "it uses libraries of this machine that no declared package installs: {}",
            host.join(", ")
        )
    })
}

/// The libraries a restored build can count on, besides those of the system.
struct Provided {
    names: HashSet<String>,
    dirs: Vec<PathBuf>,
}

impl Provided {
    /// Whether a link entry is for a library that TSI has installed or that belongs to
    /// the operating system itself (part of the identity).
    fn has(&self, lib: &str) -> bool {
        // glibc or musl, and what every compiler brings along.
        const BASE: [&str; 19] = [
            "ld-linux",
            "ld-musl",
            "ld64",
            "libanl",
            "libatomic",
            "libc",
            "libcrypt",
            "libdl",
            "libgcc_s",
            "libgomp",
            "libm",
            "libmvec",
            "libpthread",
            "libquadmath",
            "libresolv",
            "librt",
            "libstdc++",
            "libutil",
            "linux-vdso",
        ];
        if cfg!(target_os = "macos") && lib.starts_with('/') {
            // The path decides: a version that was replaced or a source tree lies in
            // the prefix too, but is not there after a restore.
            return lib.starts_with("/usr/lib/")
                || lib.starts_with("/System/")
                || self.dirs.iter().any(|d| Path::new(lib).starts_with(d));
        }
        let name = lib.rsplit('/').next().unwrap_or(lib);
        self.names.contains(name)
            || (cfg!(target_os = "macos") && name.starts_with("libswift"))
            || name.starts_with("libc.musl-")
            || BASE.iter().any(|base| {
                // The loader's name goes on with the architecture: ld-linux-x86-64.so.2.
                let loader = base.starts_with("ld-");
                name.strip_prefix(base).is_some_and(|rest| {
                    rest.starts_with(".so") || (loader && rest.starts_with('-'))
                })
            })
    }
}

/// The content of an ELF or Mach-O file, None for any other.
fn read_native(path: &Path) -> Option<Vec<u8>> {
    let mut file = fs::File::open(path).ok()?;
    let mut data = vec![0; 4];
    file.read_exact(&mut data).ok()?;
    if !is_native(&data) {
        return None;
    }
    file.read_to_end(&mut data).ok()?;
    Some(data)
}

/// Like `libraries`, with those in directories below (`lib/server/libjvm.so`).
fn nested_libraries(install_dir: &Path) -> impl Iterator<Item = String> {
    ["lib", "lib64"]
        .map(|d| install_dir.join(d))
        .into_iter()
        .flat_map(WalkDir::new)
        .flatten()
        .map(|f| f.file_name().to_string_lossy().into_owned())
        .filter(|n| is_library_name(n))
}

/// File names of the shared libraries in a package's lib directories.
fn libraries(install_dir: &Path) -> HashSet<String> {
    ["lib", "lib64"]
        .iter()
        .filter_map(|d| fs::read_dir(install_dir.join(d)).ok())
        .flat_map(|entries| entries.flatten())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| is_library_name(n))
        .collect()
}

fn is_library_name(name: &str) -> bool {
    name.ends_with(".dylib") || name.ends_with(".so") || name.contains(".so.")
}

/// ELF or Mach-O (64-bit, 32-bit, universal).
fn is_native(data: &[u8]) -> bool {
    data.starts_with(b"\x7fELF")
        || data.starts_with(b"\xcf\xfa\xed\xfe")
        || data.starts_with(b"\xce\xfa\xed\xfe")
        || data.starts_with(b"\xca\xfe\xba\xbe")
}

/// The library file names among the zero-terminated strings of a program.
/// System paths are skipped: macOS records libz as /usr/lib/libz.1.dylib.
fn library_names(data: &[u8]) -> HashSet<&str> {
    data.split(|b| *b == 0)
        .filter(|s| s.len() > 4 && s.len() < 4096)
        .filter(|s| !s.starts_with(b"/usr/lib/") && !s.starts_with(b"/System/"))
        // The name before the text check: binary data may stand before the path.
        .filter_map(|s| s.rsplit(|b| *b == b'/').next())
        .filter_map(|s| std::str::from_utf8(s).ok())
        .filter(|s| is_library_name(s))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::needed::tests::elf_needing;

    #[test]
    fn library_names_are_read_from_program_strings() {
        let data = b"\x7fELF\0\0libz.so.1\0\xff\x01/p/lib/libpng16.16.dylib\0/usr/lib/libz.1.dylib\0libfoo\0";
        let names = library_names(data);
        assert_eq!(names, HashSet::from(["libz.so.1", "libpng16.16.dylib"]));
    }

    #[test]
    fn only_libraries_nobody_declared_are_reported() {
        let t = tempfile::tempdir().unwrap();
        let mut db = Database::new(&t.path().join("db")).unwrap();
        for (name, deps) in [
            ("zlib", vec![]),
            ("png", vec!["zlib".to_string()]),
            ("extra", vec![]),
        ] {
            let dir = t.path().join(name);
            fs::create_dir_all(dir.join("lib")).unwrap();
            fs::write(dir.join(format!("lib/lib{name}.so.1")), "x").unwrap();
            db.add(name, "1", &dir, &deps).unwrap();
        }
        let app = t.path().join("app");
        fs::create_dir_all(app.join("bin")).unwrap();
        fs::write(
            app.join("bin/app"),
            b"\x7fELF\0libpng.so.1\0libzlib.so.1\0libextra.so.1\0",
        )
        .unwrap();
        // The same names in a text file mean nothing.
        fs::write(app.join("README"), "libextra.so.1").unwrap();

        let mut pkg = crate::core::package::parse_package_file(
            r#"{"name":"app","version":"1","dependencies":["png"]}"#,
        )
        .unwrap()[0]
            .clone();
        let reason = foreign_libraries(&pkg, &app, &db).unwrap();
        assert!(reason.ends_with("does not declare: extra"), "{reason}");
        pkg.build_dependencies.push("extra".into());
        assert_eq!(foreign_libraries(&pkg, &app, &db), None);

        // A compiler's runtime library is used by everything it builds.
        let gcc = t.path().join("gcc");
        fs::create_dir_all(gcc.join("lib64")).unwrap();
        fs::write(gcc.join("lib64/libstdc++.so.6"), "x").unwrap();
        db.add("gcc", "14", &gcc, &[]).unwrap();
        fs::write(app.join("bin/cxx"), elf_needing(&["libstdc++.so.6"])).unwrap();
        assert_eq!(foreign_libraries(&pkg, &app, &db), None);
    }

    #[test]
    fn libraries_of_the_machine_are_reported() {
        let t = tempfile::tempdir().unwrap();
        let db = Database::new(&t.path().join("db")).unwrap();
        let app = t.path().join("install/app-1");
        fs::create_dir_all(app.join("lib/private")).unwrap();
        fs::write(app.join("lib/private/libown.so.2"), "x").unwrap();
        let pkg = crate::core::package::parse_package_file(r#"{"name":"app","version":"1"}"#)
            .unwrap()[0]
            .clone();
        let base = ["libc.so.6", "ld-linux-x86-64.so.2", "libstdc++.so.6"];
        let own = ["libown.so.2"];
        fs::write(app.join("app"), elf_needing(&[&base[..], &own].concat())).unwrap();
        assert_eq!(foreign_libraries(&pkg, &app, &db), None);

        fs::write(app.join("app"), elf_needing(&["libcurl.so.4", "libc.so.6"])).unwrap();
        let reason = foreign_libraries(&pkg, &app, &db).unwrap();
        assert!(
            reason.ends_with("package installs: libcurl.so.4"),
            "{reason}"
        );
        fs::write(app.join("app"), elf_needing(&["libc-client.so.2007e"])).unwrap();
        assert!(foreign_libraries(&pkg, &app, &db).is_some());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn on_macos_the_path_of_a_library_decides() {
        let provided = Provided {
            names: HashSet::from(["libz.1.dylib".to_string()]),
            dirs: vec!["/opt/tsi/install/zlib-1.3".into()],
        };
        // Also when TSI has a library of that name.
        assert!(!provided.has("/opt/homebrew/opt/zlib/lib/libz.1.dylib"));
        // The version an upgrade is replacing right now.
        assert!(!provided.has("/opt/tsi/install/zlib-1.2/lib/libz.1.dylib"));
        assert!(provided.has("/opt/tsi/install/zlib-1.3/lib/libz.1.dylib"));
        assert!(provided.has("/usr/lib/libz.1.dylib"));
        assert!(provided.has("@rpath/libz.1.dylib"));
        assert!(!provided.has("@rpath/libfoo.dylib"));
    }

    #[test]
    fn declared_libraries_count_wherever_they_are_and_whoever_else_has_them() {
        let t = tempfile::tempdir().unwrap();
        let mut db = Database::new(&t.path().join("db")).unwrap();
        for (name, lib) in [
            ("jpeg", "lib/libjpeg.so.8"),
            ("jpeg-turbo", "lib/libjpeg.so.8"),
            ("java", "lib/server/libjvm.so"),
        ] {
            let dir = t.path().join(name);
            fs::create_dir_all(dir.join(lib).parent().unwrap()).unwrap();
            fs::write(dir.join(lib), "x").unwrap();
            db.add(name, "1", &dir, &[]).unwrap();
        }
        let app = t.path().join("app");
        fs::create_dir_all(&app).unwrap();
        fs::write(app.join("app"), elf_needing(&["libjpeg.so.8", "libjvm.so"])).unwrap();
        let mut pkg = crate::core::package::parse_package_file(
            r#"{"name":"app","version":"1","dependencies":["jpeg","java"]}"#,
        )
        .unwrap()[0]
            .clone();
        assert_eq!(foreign_libraries(&pkg, &app, &db), None);
        pkg.dependencies.pop();
        assert!(foreign_libraries(&pkg, &app, &db).is_some());
    }

    #[cfg(unix)]
    #[test]
    fn special_permissions_survive() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let (built, restored) = (t.path().join("built"), t.path().join("restored"));
        fs::create_dir(&built).unwrap();
        fs::write(built.join("helper"), "x").unwrap();
        fs::set_permissions(built.join("helper"), fs::Permissions::from_mode(0o4755)).unwrap();
        let pkg = crate::core::package::parse_package_file(r#"{"name":"app","version":"1"}"#)
            .unwrap()[0]
            .clone();
        let id = Identity {
            hash: "h".into(),
            inputs: serde_json::Value::Null,
        };
        let cache = Cache::new(&t.path().join("cache"));
        cache.store(&pkg, &id, &built, false).unwrap();
        assert!(cache.restore(&pkg, &id, &restored).unwrap());
        let mode = fs::metadata(restored.join("helper"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o7777, 0o4755);
    }

    #[cfg(unix)]
    #[test]
    fn a_read_only_cache_is_no_error() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("cache/v1");
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
        if fs::create_dir(dir.join("root-may-write")).is_ok() {
            return; // running as root
        }
        let pkg = crate::core::package::parse_package_file(r#"{"name":"app","version":"1"}"#)
            .unwrap()[0]
            .clone();
        let id = Identity {
            hash: "h".into(),
            inputs: serde_json::Value::Null,
        };
        let stored = Cache::new(&t.path().join("cache")).store(&pkg, &id, t.path(), false);
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        stored.unwrap();
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
    }

    // Windows does not open a directory as a file, which setting its time needs.
    #[cfg(unix)]
    #[test]
    fn only_old_staging_directories_are_removed() {
        let t = tempfile::tempdir().unwrap();
        for name in [".old.1.2.tmp", ".new.1.2.tmp", "old-1-abc"] {
            fs::create_dir(t.path().join(name)).unwrap();
        }
        let long_ago = std::time::SystemTime::now() - 2 * ABANDONED;
        for name in [".old.1.2.tmp", "old-1-abc"] {
            let dir = fs::File::open(t.path().join(name)).unwrap();
            dir.set_modified(long_ago).unwrap();
        }
        remove_abandoned(t.path());
        assert!(!t.path().join(".old.1.2.tmp").exists());
        assert!(t.path().join(".new.1.2.tmp").exists() && t.path().join("old-1-abc").exists());
    }
}
