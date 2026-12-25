//! The build cache: finished builds in a directory, found by build identity.
//!
//! Point several machines, users or CI jobs at one directory and each package
//! is compiled once. The prefix is part of the identity, because builds contain
//! absolute paths, so sharing works between installations at the same path.
//!
//! The checksum stored beside a build catches damage, not tampering: whoever can
//! write to the directory decides what gets installed from it.

use crate::core::database::Database;
use crate::core::identity::Identity;
use crate::core::package::{parse_package_spec, Package};
use crate::util::sha256;
use anyhow::{bail, Context, Result};
use flate2::{read::GzDecoder, write::GzEncoder, Compression};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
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
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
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
        fs::create_dir_all(&self.dir).context("Create cache dir")?;
        // Built beside the final place and renamed, so a reader or an interrupted
        // write never leaves half an entry under the real name.
        let staging = Staging::new(&self.dir, &entry)?;
        fs::create_dir_all(&staging.0)?;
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

/// A temporary sibling directory, removed on every way out unless it was renamed.
struct Staging(PathBuf);

impl Staging {
    fn new(parent: &Path, target: &Path) -> Result<Self> {
        let name = target.file_name().context("Target has no name")?;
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

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Installed packages whose libraries `pkg` uses although nothing it depends on
/// brings them in.
///
/// All builds share one prefix, so a configure script finds whatever happens to
/// be installed. Such a build runs here, but on a machine that restores it from
/// the cache the library is missing. It is found by looking for the library file
/// names, which linkers write into the program as text. A name that appears for
/// another reason keeps a build out of the cache, which is the safe mistake.
pub fn undeclared_libraries(pkg: &Package, install_dir: &Path, db: &Database) -> Vec<String> {
    let mut declared: HashSet<String> = HashSet::from([pkg.name.clone()]);
    let mut todo: Vec<String> = pkg
        .dependencies
        .iter()
        .chain(&pkg.build_dependencies)
        .cloned()
        .collect();
    while let Some(spec) = todo.pop() {
        let (name, _) = parse_package_spec(&spec);
        if let Some(p) = db.get(&name) {
            if declared.insert(name) {
                todo.extend(p.dependencies.iter().cloned());
            }
        }
    }

    let own = libraries(install_dir);
    let mut foreign: Vec<(String, HashSet<String>)> = db
        .list()
        .iter()
        .filter(|p| !declared.contains(&p.name))
        .map(|p| {
            let libs = libraries(Path::new(&p.install_path));
            (p.name.clone(), libs.difference(&own).cloned().collect())
        })
        .collect();

    let mut found = Vec::new();
    for file in WalkDir::new(install_dir).into_iter().flatten() {
        if foreign.is_empty() || !file.file_type().is_file() {
            continue;
        }
        let Ok(data) = fs::read(file.path()) else {
            continue;
        };
        if !is_native(&data) {
            continue;
        }
        let names = library_names(&data);
        foreign.retain(|(name, libs)| {
            let hit = libs.iter().any(|l| names.contains(l.as_str()));
            if hit {
                found.push(name.clone());
            }
            !hit
        });
    }
    found.sort();
    found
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
        assert_eq!(undeclared_libraries(&pkg, &app, &db), vec!["extra"]);
        pkg.build_dependencies.push("extra".into());
        assert!(undeclared_libraries(&pkg, &app, &db).is_empty());
    }
}
