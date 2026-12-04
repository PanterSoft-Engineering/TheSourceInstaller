//! `tsi.lock`: a reproducible record of installed packages, and the checks that
//! decide whether a package definition still matches a lock entry.

use crate::core::database::Database;
use crate::core::package::Package;
use crate::core::registry::Registry;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

pub const LOCK_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct LockEntry {
    pub name: String,
    pub version: String,
    pub source_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Git revision: commit, else tag, else branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rev: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default)]
    pub dependencies: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct LockFile {
    pub lock_version: u32,
    pub tsi_version: String,
    #[serde(default, rename = "package")]
    pub packages: Vec<LockEntry>,
}

impl LockEntry {
    fn from_parts(name: &str, version: &str, pkg: Option<&Package>, deps: &[String]) -> Self {
        let mut dependencies = deps.to_vec();
        dependencies.sort();
        dependencies.dedup();
        let (source_type, url, rev, sha256) = match pkg {
            Some(p) if p.build_system == "meta" => ("none".to_string(), None, None, None),
            Some(p) => {
                let rev = if p.source.source_type == "git" {
                    p.source
                        .commit
                        .clone()
                        .or_else(|| p.source.tag.clone())
                        .or_else(|| p.source.branch.clone())
                } else {
                    None
                };
                (
                    p.source.source_type.clone(),
                    p.source.url.clone(),
                    rev,
                    p.source.sha256.clone(),
                )
            }
            None => ("unknown".to_string(), None, None, None),
        };
        Self {
            name: name.to_string(),
            version: version.to_string(),
            source_type,
            url,
            rev,
            sha256,
            dependencies,
        }
    }

    pub fn spec(&self) -> String {
        format!("{}@{}", self.name, self.version)
    }
}

impl LockFile {
    /// Builds a lock from the installed set, taking source data from the
    /// registry definition of each installed version. Sorted by name.
    pub fn from_installed(db: &Database, registry: &Registry) -> Self {
        let mut packages: Vec<LockEntry> = db
            .list()
            .iter()
            .map(|i| {
                let def = registry.get(&format!("{}@{}", i.name, i.version));
                LockEntry::from_parts(&i.name, &i.version, def, &i.dependencies)
            })
            .collect();
        packages.sort_by(|a, b| a.name.cmp(&b.name));
        Self {
            lock_version: LOCK_VERSION,
            tsi_version: env!("CARGO_PKG_VERSION").to_string(),
            packages,
        }
    }

    pub fn to_toml(&self) -> Result<String> {
        toml::to_string_pretty(self).context("Failed to serialize lock file")
    }

    pub fn parse(text: &str) -> Result<Self> {
        let lock: LockFile = toml::from_str(text).context("Failed to parse lock file")?;
        if lock.lock_version != LOCK_VERSION {
            anyhow::bail!(
                "Unsupported lock_version {} (this tsi understands {})",
                lock.lock_version,
                LOCK_VERSION
            );
        }
        Ok(lock)
    }

    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("Failed to read lock file {}", path.display()))?;
        Self::parse(&text).with_context(|| format!("In {}", path.display()))
    }
}

/// Compares a lock entry with the current definition. Returns one message per
/// problem; empty means the definition still matches.
pub fn verify_entry(entry: &LockEntry, registry: &Registry) -> Vec<String> {
    let spec = entry.spec();
    let Some(def) = registry.get(&spec) else {
        let reason = if registry.get_versions(&entry.name).is_none() {
            "no package definition"
        } else {
            "version not available in the package definitions"
        };
        return vec![format!("{}: {}", spec, reason)];
    };
    let mut problems = Vec::new();
    if entry.url != def.source.url {
        problems.push(format!(
            "{}: url differs (lock: {}, definition: {})",
            spec,
            entry.url.as_deref().unwrap_or("none"),
            def.source.url.as_deref().unwrap_or("none")
        ));
    }
    if let Some(locked) = &entry.sha256 {
        match &def.source.sha256 {
            Some(cur) if cur.eq_ignore_ascii_case(locked) => {}
            other => problems.push(format!(
                "{}: sha256 differs (lock: {}, definition: {})",
                spec,
                locked,
                other.as_deref().unwrap_or("none")
            )),
        }
    }
    problems
}
