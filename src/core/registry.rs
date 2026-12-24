use crate::core::package::{parse_package_file, parse_package_spec, Package};
use anyhow::{Context, Result};
use std::collections::HashMap;
use std::path::Path;
use walkdir::WalkDir;

#[derive(Debug, Default)]
pub struct Registry {
    packages: HashMap<String, Vec<Package>>,
}

impl Registry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Loads all package JSON files from a directory. Parse errors are logged and skipped (best-effort).
    pub fn load_from_dir(dir: &Path) -> Result<Self> {
        let mut registry = Self::new();
        for entry in WalkDir::new(dir)
            .max_depth(1)
            .into_iter()
            .filter_map(|e| e.ok())
        {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "json") {
                let json = std::fs::read_to_string(path)
                    .with_context(|| format!("Failed to read {}", path.display()))?;
                match parse_package_file(&json) {
                    Ok(pkgs) => {
                        for pkg in pkgs {
                            registry
                                .packages
                                .entry(pkg.name.clone())
                                .or_default()
                                .push(pkg);
                        }
                    }
                    Err(e) => {
                        log::warn!("Skipping {} (parse error): {}", path.display(), e);
                    }
                }
            }
        }
        for versions in registry.packages.values_mut() {
            versions.sort_by(|a, b| semver_compare(&b.version, &a.version));
        }
        Ok(registry)
    }

    pub fn get(&self, spec: &str) -> Option<&Package> {
        let (name, version) = parse_package_spec(spec);
        let versions = self.packages.get(&name)?;
        match version {
            None => versions.first(),
            Some(v) => versions.iter().find(|p| p.version == v),
        }
    }

    /// The error for a spec `get` has no answer to: says whether the name or only
    /// the version is unknown, and what the user may have meant.
    pub fn not_found(&self, spec: &str) -> anyhow::Error {
        let (name, _) = parse_package_spec(spec);
        if let Some(versions) = self.packages.get(&name) {
            let shown: Vec<&str> = versions
                .iter()
                .take(5)
                .map(|p| p.version.as_str())
                .collect();
            return anyhow::anyhow!(
                "Package not found: {} (newest versions of {}: {}; all: tsi info {})",
                spec,
                name,
                shown.join(", "),
                name
            );
        }
        let similar = self.similar_names(&name);
        if similar.is_empty() {
            anyhow::anyhow!("Package not found: {}", spec)
        } else {
            anyhow::anyhow!(
                "Package not found: {}. Did you mean: {}?",
                spec,
                similar.join(", ")
            )
        }
    }

    /// Up to three package names close to `name`, best first.
    fn similar_names(&self, name: &str) -> Vec<&str> {
        let name = name.to_lowercase();
        let limit = (name.chars().count() / 3).max(1);
        let mut hits: Vec<(usize, &str)> = self
            .packages
            .keys()
            .filter_map(|k| {
                let distance = edit_distance(&name, &k.to_lowercase());
                (distance <= limit).then_some((distance, k.as_str()))
            })
            .collect();
        hits.sort();
        hits.into_iter().take(3).map(|(_, k)| k).collect()
    }

    pub fn get_versions(&self, name: &str) -> Option<&[Package]> {
        self.packages.get(name).map(|v| v.as_slice())
    }

    pub fn all_packages(&self) -> impl Iterator<Item = &Package> {
        self.packages.values().flat_map(|v| v.iter())
    }

    pub fn package_names(&self) -> impl Iterator<Item = &String> {
        self.packages.keys()
    }

    pub fn search(&self, query: &str) -> Vec<&Package> {
        let q = query.to_lowercase();
        let mut results: Vec<&Package> = self
            .packages
            .values()
            .filter_map(|versions| versions.first())
            .filter(|p| {
                p.name.to_lowercase().contains(&q) || p.description.to_lowercase().contains(&q)
            })
            .collect();
        results.sort_by(|a, b| a.name.cmp(&b.name));
        results
    }

    pub fn count(&self) -> usize {
        self.packages.len()
    }
}

/// Levenshtein distance: single-character edits that turn `a` into `b`.
fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let substitute = diagonal + usize::from(ca != *cb);
            diagonal = row[j + 1];
            row[j + 1] = substitute.min(row[j] + 1).min(diagonal + 1);
        }
    }
    row[b.len()]
}

fn semver_compare(a: &str, b: &str) -> std::cmp::Ordering {
    let a_parts: Vec<&str> = a.split(&['.', '-', '_'][..]).collect();
    let b_parts: Vec<&str> = b.split(&['.', '-', '_'][..]).collect();
    for i in 0..a_parts.len().max(b_parts.len()) {
        let a_val = a_parts.get(i);
        let b_val = b_parts.get(i);
        // A segment that's present but fails to parse (e.g. "rc1") is a
        // pre-release identifier and must sort lower than a numeric/absent
        // segment (which represents a genuine release), not be treated as
        // an equal "0".
        let a_nonnumeric = a_val.is_some_and(|s| s.parse::<u64>().is_err());
        let b_nonnumeric = b_val.is_some_and(|s| s.parse::<u64>().is_err());
        if a_nonnumeric != b_nonnumeric {
            return if a_nonnumeric {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Greater
            };
        }
        let a_num: u64 = a_val.and_then(|s| s.parse().ok()).unwrap_or(0);
        let b_num: u64 = b_val.and_then(|s| s.parse().ok()).unwrap_or(0);
        match a_num.cmp(&b_num) {
            std::cmp::Ordering::Equal => continue,
            o => return o,
        }
    }
    std::cmp::Ordering::Equal
}

#[cfg(test)]
mod semver_compare_tests {
    use super::semver_compare;

    #[test]
    fn release_sorts_above_its_own_prerelease() {
        assert_eq!(
            semver_compare("3.0.0", "3.0.0-rc1"),
            std::cmp::Ordering::Greater
        );
    }
}
