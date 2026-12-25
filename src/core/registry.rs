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

/// Orders versions like `scripts/sort-versions.py` of tsi-packages does.
fn semver_compare(a: &str, b: &str) -> std::cmp::Ordering {
    let (a, b) = (version_parts(a), version_parts(b));
    // Where one version ends, the other's next part decides: a pre-release marker
    // makes it older, anything else (`3.6` and `3.6a`, `1.2` and `1.2.1`) newer.
    let end = (1, 0, String::new());
    (0..a.len().max(b.len()))
        .map(|i| a.get(i).unwrap_or(&end).cmp(b.get(i).unwrap_or(&end)))
        .find(|o| o.is_ne())
        .unwrap_or(std::cmp::Ordering::Equal)
}

const AFTER_RELEASE: [&str; 10] = [
    "final", "ga", "p", "patch", "pl", "post", "r", "release", "sp", "stable",
];

/// Runs of digits and of letters as (rank, number, text). Ranks: 0 pre-release
/// marker, 1 end of the version, 2 other letters, 3 number.
fn version_parts(version: &str) -> Vec<(u8, u64, String)> {
    let mut parts = Vec::new();
    for token in version.split(['.', '-', '_', '+']) {
        let mut rest = token;
        while let Some(first) = rest.chars().next() {
            let digits = first.is_ascii_digit();
            let len = rest
                .find(|c: char| c.is_ascii_digit() != digits)
                .unwrap_or(rest.len());
            let (chunk, tail) = rest.split_at(len);
            rest = tail;
            parts.push(if digits {
                (3, chunk.parse().unwrap_or(u64::MAX), String::new())
            } else {
                let text = chunk.to_lowercase();
                let marker = match text.as_str() {
                    "alpha" | "beta" | "pre" | "preview" | "rc" | "dev" | "snapshot"
                    | "milestone" | "nightly" | "canary" => true,
                    // `2.1.0b1` is a beta, `3.6b` a release.
                    "a" | "b" => !tail.is_empty(),
                    // A word of its own is one too (`-preview1`, `-SNAPSHOT`, `-M1`),
                    // unless it says the opposite.
                    _ => {
                        chunk.len() + tail.len() == token.len() && !AFTER_RELEASE.contains(&&*text)
                    }
                };
                (if marker { 0 } else { 2 }, 0, text)
            });
        }
    }
    parts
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

    #[test]
    fn letters_after_a_number_are_a_later_release_unless_they_mark_a_prerelease() {
        let newest_first = [
            "3.8a", "3.7c", "3.6a", "3.6", "3.6-rc2", "3.6-rc", "3.6b1", "3.5a", "3.5",
        ];
        let mut sorted = newest_first.to_vec();
        sorted.reverse();
        sorted.sort_by(|a, b| semver_compare(b, a));
        assert_eq!(sorted, newest_first);
        for (newer, older) in [
            ("1.1.1w", "1.1.1"),
            ("10.5p1", "10.4p2"),
            ("2.1.0", "2.1.0b1"),
            ("1.76.0", "1.76.0-pre1"),
            ("1.10", "1.9"),
            ("3.0.0", "3.0.0-preview1"),
            ("3.0.0", "3.0.0-SNAPSHOT"),
            ("3.0.0", "3.0.0-M1"),
            ("2.0.0", "2.0.0preview2"),
            ("5.9.4-stable", "5.9.4"),
        ] {
            assert!(semver_compare(newer, older).is_gt(), "{newer} > {older}");
        }
    }
}
