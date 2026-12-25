use crate::core::package::parse_package_spec;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashSet};
use std::path::Path;

const SCHEMA_VERSION: u32 = 1;

/// The one older version kept on disk after an upgrade so `tsi rollback` can restore it.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct PreviousVersion {
    pub version: String,
    pub install_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_id: Option<String>,
    /// None when an older TSI recorded it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dependencies: Option<Vec<String>>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct InstalledPackage {
    pub name: String,
    pub version: String,
    pub install_path: String,
    pub installed_at: i64,
    #[serde(default)]
    pub dependencies: Vec<String>,
    /// Older databases have no such field; it loads as `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<PreviousVersion>,
    /// See `core::identity`. Missing for builds that cannot be identified and for
    /// everything installed before TSI recorded it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_id: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
struct DatabaseFile {
    #[serde(default)]
    schema_version: u32,
    installed: Vec<InstalledPackage>,
}

#[derive(Debug)]
pub struct Database {
    path: std::path::PathBuf,
    packages: Vec<InstalledPackage>,
}

fn read_db_file(path: &Path) -> Result<Vec<InstalledPackage>> {
    if !path.exists() {
        return Ok(vec![]);
    }
    let json = std::fs::read_to_string(path).context("Failed to read database")?;
    let db: DatabaseFile =
        serde_json::from_str(&json).context("Failed to parse database (it may be corrupted)")?;
    Ok(db.installed)
}

impl Database {
    pub fn new(db_dir: &Path) -> Result<Self> {
        let path = db_dir.join("installed.json");
        let packages = read_db_file(&path)?;
        Ok(Self { path, packages })
    }

    pub fn load(&mut self) -> Result<()> {
        self.packages = read_db_file(&self.path)?;
        Ok(())
    }

    fn save(&self) -> Result<()> {
        let db = DatabaseFile {
            schema_version: SCHEMA_VERSION,
            installed: self.packages.clone(),
        };
        let json = serde_json::to_string_pretty(&db).context("Failed to serialize database")?;
        // Created on the first write, so commands that only read leave no trace and
        // work on a read-only prefix.
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).context("Failed to create database directory")?;
        }
        // Write-then-rename: a crash or full disk mid-write must not leave a truncated
        // installed.json behind, which would lose the record of every installed package.
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, json).context("Failed to write database")?;
        std::fs::rename(&tmp, &self.path).context("Failed to commit database")?;
        Ok(())
    }

    pub fn is_installed(&self, name: &str) -> bool {
        self.packages.iter().any(|p| p.name == name)
    }

    pub fn add(
        &mut self,
        name: &str,
        version: &str,
        install_path: &Path,
        deps: &[String],
    ) -> Result<()> {
        let installed_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);

        if let Some(existing) = self.packages.iter_mut().find(|p| p.name == name) {
            existing.version = version.to_string();
            existing.install_path = install_path.to_string_lossy().to_string();
            existing.installed_at = installed_at;
            existing.dependencies = deps.to_vec();
            // Belongs to the build that was just replaced.
            existing.build_id = None;
        } else {
            self.packages.push(InstalledPackage {
                name: name.to_string(),
                version: version.to_string(),
                install_path: install_path.to_string_lossy().to_string(),
                installed_at,
                dependencies: deps.to_vec(),
                previous: None,
                build_id: None,
            });
        }
        self.save()
    }

    pub fn remove(&mut self, name: &str) -> Result<bool> {
        if let Some(pos) = self.packages.iter().position(|p| p.name == name) {
            self.packages.remove(pos);
            self.save()?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Sets (or clears) the kept previous version of an installed package.
    pub fn set_previous(&mut self, name: &str, previous: Option<PreviousVersion>) -> Result<()> {
        let pkg = self
            .packages
            .iter_mut()
            .find(|p| p.name == name)
            .with_context(|| format!("{} is not installed", name))?;
        pkg.previous = previous;
        self.save()
    }

    /// Records which build of an installed package this is.
    pub fn set_build_id(&mut self, name: &str, build_id: Option<String>) -> Result<()> {
        let pkg = self
            .packages
            .iter_mut()
            .find(|p| p.name == name)
            .with_context(|| format!("{} is not installed", name))?;
        pkg.build_id = build_id;
        self.save()
    }

    pub fn get(&self, name: &str) -> Option<&InstalledPackage> {
        self.packages.iter().find(|p| p.name == name)
    }

    pub fn list(&self) -> &[InstalledPackage] {
        &self.packages
    }

    /// Everything `specs` bring in, followed through the installed packages. A name
    /// that is not installed is part of the result but leads nowhere.
    pub fn closure<'a>(&self, specs: impl Iterator<Item = &'a String>) -> BTreeSet<String> {
        let mut names = BTreeSet::new();
        let mut todo: Vec<String> = specs.cloned().collect();
        while let Some(spec) = todo.pop() {
            let (name, _) = parse_package_spec(&spec);
            if names.insert(name.clone()) {
                if let Some(p) = self.get(&name) {
                    todo.extend(p.dependencies.iter().cloned());
                }
            }
        }
        names
    }

    /// Names of installed packages that depend on `name`. Removing `name` while this is
    /// non-empty leaves those packages with missing libraries/headers.
    pub fn reverse_dependencies(&self, name: &str) -> Vec<String> {
        let mut names: Vec<String> = self
            .packages
            .iter()
            .filter(|p| p.name != name && p.dependencies.iter().any(|d| d == name))
            .map(|p| p.name.clone())
            .collect();
        names.sort();
        names
    }

    pub fn installed_set(&self) -> HashSet<String> {
        self.packages.iter().map(|p| p.name.clone()).collect()
    }
}
