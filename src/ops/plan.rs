//! The one path from "the user wants these packages" to finished builds.
//!
//! `install`, `upgrade` and `bootstrap` all go through `plan` (decide what to
//! build, in which order, without touching the disk) and `execute` (do it), so a
//! rule added here holds for every command. `install --dry-run` is `plan` alone.

use crate::core::bootstrap;
use crate::core::config::Config;
use crate::core::database::Database;
use crate::core::identity::{self, Identity};
use crate::core::package::{parse_package_spec, Package};
use crate::core::registry::Registry;
use crate::core::resolver;
use crate::ops::build::{build_env_with_package, log_path};
use crate::ops::cache::{foreign_libraries, Cache};
use crate::ops::fetch;
use crate::ops::install::{self, install_package};
use crate::ops::link;
use crate::ops::view;
use crate::ui;
use crate::util::sha256;
use anyhow::{Context, Result};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// The packages to build for `spec`, dependencies first, leaving out everything
/// in `installed`. Fails when one of them does not support this machine, before
/// a long source build has been started for its dependencies.
pub fn plan(registry: &Registry, spec: &str, installed: &HashSet<String>) -> Result<Vec<Package>> {
    let order = resolver::get_build_order(&resolver::resolve(registry, spec, installed)?);
    ensure_supported(&order)?;
    Ok(order)
}

/// Fails when a package declares platforms and this machine is not among them.
pub fn ensure_supported(packages: &[Package]) -> Result<()> {
    if let Some(bad) = packages.iter().find(|p| !p.supports_host()) {
        anyhow::bail!(
            "Unsupported on platform '{}-{}': {} (supported: {})",
            crate::platform::os_name(),
            crate::platform::arch_name(),
            bad.name,
            bad.platforms.join(", ")
        );
    }
    Ok(())
}

pub struct ExecuteOptions<'a> {
    pub prefix: &'a Path,
    pub config: &'a Config,
    /// Replace what is installed, and start from fresh sources.
    pub force: bool,
    /// Build even when the cache has this build (`tsi install --force`).
    pub rebuild: bool,
    pub verbose: bool,
}

/// Fetches, builds, links and records every package of a plan, in order.
pub fn execute(packages: &[Package], db: &mut Database, opts: &ExecuteOptions) -> Result<()> {
    let cache = opts.config.cache_dir().map(|dir| Cache::new(&dir));
    install::restore_interrupted(db)?;
    view::repair(opts.prefix, db).context("Complete the views of installed packages")?;
    for pkg in packages {
        // Checked per package: the toolchain may become complete along the way.
        let isolated = opts.config.strict_isolation
            && bootstrap::is_bootstrap_complete(db)
            && !bootstrap::is_bootstrap_package(&pkg.name);

        let is_meta = pkg.build_system == "meta";
        if !is_meta {
            view::create(opts.prefix, pkg, db)
                .with_context(|| format!("Collect the dependencies of {}", pkg.spec()))?;
        }
        let env = build_env_with_package(opts.prefix, pkg, isolated);
        let mut id = identity::of(pkg, db, opts.prefix, isolated, &env);
        let mut damaged = false;
        if let (Some(cache), Ok(id), false) = (&cache, &id, is_meta || opts.rebuild) {
            match restore(cache, pkg, id, db, opts.prefix) {
                Ok(true) => {
                    ui::output::section(format!(
                        "Restored {} {} from cache",
                        pkg.name, pkg.version
                    ));
                    continue;
                }
                Ok(false) => {}
                // A cache that cannot be read is a missing convenience, not a reason to
                // fail: build, and put a good copy in its place.
                Err(e) => {
                    ui::output::warning(format!("Cannot use the cached {}: {e:#}", pkg.spec()));
                    damaged = true;
                }
            }
        }

        if is_meta {
            // Nothing is fetched or built, so saying so beats printing
            // "Fetching ... (git)" for a package that has no source at all.
            ui::output::section(format!(
                "Recording metapackage {} {}",
                pkg.name, pkg.version
            ));
        } else {
            ui::output::section(format!("Fetching {}-{}", pkg.name, pkg.version));
            ui::output::detail(pkg.source.url.as_deref().unwrap_or("(local)"));
            if pkg.source.is_unverified_download() {
                ui::output::warning(format!(
                    "{} has no checksum in its package definition; the download cannot be verified",
                    pkg.spec()
                ));
            }
            ui::output::section(format!("Building {} {}", pkg.name, pkg.version));
        }
        let built = if is_meta {
            Ok(())
        } else {
            discard_other_tree(pkg, opts.prefix, id.as_ref().ok(), db)
        }
        .and_then(|()| install_package(pkg, opts.prefix, db, opts.force, isolated, opts.verbose));
        // Also after a failure: a version that stays installed gets its own files back.
        let views = view::refresh(opts.prefix, &pkg.name, db);
        if let Err(e) = built {
            if db.get(&pkg.name).is_none_or(|p| p.version != pkg.version) {
                let _ = view::remove(opts.prefix, &install_dir(pkg, opts.prefix));
            }
            if let Err(views) = views {
                ui::output::warning(format!("Views were not updated: {views:#}"));
            }
            return Err(e);
        }
        views?;
        if !is_meta {
            // Checked with and without a cache: what is built on top of this package
            // must not count as identified either.
            if let Some(reason) = foreign_libraries(pkg, &install_dir(pkg, opts.prefix), db) {
                id = Err(reason);
                // The next build starts from fresh sources: once that library is
                // gone, nothing would show that this tree was built with it.
                let _ = std::fs::remove_file(tree_marker(pkg, opts.prefix));
            }
        }
        db.set_build_id(&pkg.name, id.as_ref().ok().map(|i| i.hash.clone()))?;
        if let (Some(cache), false) = (&cache, is_meta) {
            let stored = id.and_then(|id| {
                cache
                    .store(
                        pkg,
                        &id,
                        &install_dir(pkg, opts.prefix),
                        opts.rebuild || damaged,
                    )
                    .map_err(|e| format!("{e:#}"))
            });
            if let Err(reason) = stored {
                ui::output::warning(format!("Not cached: {}: {reason}", pkg.spec()));
            }
        }
        if !is_meta {
            ui::output::section(format!(
                "Linked {} {} into {}",
                pkg.name,
                pkg.version,
                opts.prefix.display()
            ));
        }
    }
    Ok(())
}

fn install_dir(pkg: &Package, prefix: &Path) -> PathBuf {
    prefix
        .join("install")
        .join(format!("{}-{}", pkg.name, pkg.version))
}

/// Removes a tree with write-protected directories, as Go's module cache has.
fn remove_read_only(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    for entry in walkdir::WalkDir::new(dir).into_iter().flatten() {
        use std::os::unix::fs::PermissionsExt;
        if entry.file_type().is_dir() {
            std::fs::set_permissions(entry.path(), std::fs::Permissions::from_mode(0o755))?;
        }
    }
    std::fs::remove_dir_all(dir)
}

/// Records which build the kept source and build trees belong to.
fn tree_marker(pkg: &Package, prefix: &Path) -> PathBuf {
    let name = format!(".{}-{}.identity", pkg.name, pkg.version);
    prefix.join("sources").join(name)
}

/// Removes the source and build trees left by a build with another identity.
///
/// They are kept so that a failed build can be retried, but `make` in a tree made
/// with other flags, patches or sources may find everything up to date and
/// install the old result under the new identity.
///
/// The installed packages count as well: a failed build may already have linked
/// against one that nobody declared, and that is uninstalled before the retry.
///
/// Without an identity the definition and its patches stand in for it. That never
/// equals a real identity, so such a tree is not used for an identified build.
fn discard_other_tree(
    pkg: &Package,
    prefix: &Path,
    id: Option<&Identity>,
    db: &Database,
) -> Result<()> {
    let tree = format!("{}-{}", pkg.name, pkg.version);
    let sources = prefix.join("sources");
    let marker = tree_marker(pkg, prefix);
    let build = match id {
        Some(id) => id.hash.clone(),
        None => {
            // As a value first: that sorts `env`, which otherwise differs between runs.
            let definition = serde_json::to_value(pkg).context("Describe the build")?;
            let patches = identity::patches(pkg, prefix);
            let inputs = format!("{} {definition}{patches:?}", identity::RECIPE);
            format!("unidentified {}", sha256::sha256_hex(inputs.as_bytes()))
        }
    };
    let mut installed: Vec<&str> = db.list().iter().map(|p| p.install_path.as_str()).collect();
    installed.sort();
    let state = format!("{build}\n{}\n", installed.join("\n"));
    let kept = std::fs::read_to_string(&marker).unwrap_or_default();
    if kept == state {
        return Ok(());
    }
    // A checksum tells whether a kept archive is the right one. Without it, one
    // from another definition may come from another address.
    if pkg.source.is_unverified_download() && kept.lines().next() != Some(build.as_str()) {
        fetch::discard_archive(pkg, &sources)?;
    }
    for dir in [sources.join(&tree), prefix.join("build").join(&tree)] {
        if dir.exists() {
            std::fs::remove_dir_all(&dir)
                .or_else(|_| remove_read_only(&dir))
                .with_context(|| format!("Remove outdated {}", dir.display()))?;
        }
    }
    std::fs::create_dir_all(&sources).context("Create sources dir")?;
    std::fs::write(&marker, state).context("Record the identity of the source tree")
}

/// Installs `pkg` from the cache. `Ok(false)` when the cache does not have it.
fn restore(
    cache: &Cache,
    pkg: &Package,
    id: &Identity,
    db: &mut Database,
    prefix: &Path,
) -> Result<bool> {
    let install_dir = install_dir(pkg, prefix);
    if !cache.restore(pkg, id, &install_dir)? {
        return Ok(false);
    }
    link::create_symlinks(&install_dir, &prefix.join("install"))?;
    let deps: Vec<String> = pkg
        .dependencies
        .iter()
        .chain(&pkg.build_dependencies)
        .cloned()
        .collect();
    db.add(&pkg.name, &pkg.version, &install_dir, &deps)?;
    db.set_build_id(&pkg.name, Some(id.hash.clone()))?;
    view::refresh(prefix, &pkg.name, db)?;
    // The log of an earlier failed build; the package works now.
    let _ = std::fs::remove_file(log_path(prefix, &pkg.name));
    Ok(true)
}

/// Installed packages that need `name` at run time, as `name@version` specs.
///
/// The database records run-time and build-time dependencies together, so the
/// package definition decides: replacing cmake must not flag everything it built.
/// Without a definition for the installed version the recorded list is used.
pub fn runtime_dependents(name: &str, db: &Database, registry: &Registry) -> Vec<String> {
    let mut specs: Vec<String> = db
        .list()
        .iter()
        .filter(|p| p.name != name)
        .filter(|p| {
            let spec = format!("{}@{}", p.name, p.version);
            let deps = registry
                .get(&spec)
                .map_or(&p.dependencies, |def| &def.dependencies);
            deps.iter().any(|d| parse_package_spec(d).0 == name)
        })
        .map(|p| format!("{}@{}", p.name, p.version))
        .collect();
    specs.sort();
    specs
}

/// Collects, over one command, which installed packages were built against a
/// version that has been replaced. Report once at the end, also after a failure:
/// a package still to be built in the same run is not out of step.
#[derive(Default)]
pub struct StaleDependents {
    entries: Vec<(String, Vec<String>)>,
}

impl StaleDependents {
    /// These packages were just built, so they link against what is installed now.
    pub fn built(&mut self, packages: &[Package]) {
        for (_, dependents) in &mut self.entries {
            dependents.retain(|spec| {
                let (name, _) = parse_package_spec(spec);
                !packages.iter().any(|p| p.name == name)
            });
        }
    }

    /// The installed version of `name` was replaced by another one.
    pub fn replaced(&mut self, name: &str, db: &Database, registry: &Registry) {
        self.entries
            .push((name.to_string(), runtime_dependents(name, db, registry)));
    }

    pub fn report(&self, registry: &Registry) {
        // A version without a definition cannot be rebuilt, only upgraded.
        let mut rebuild: Vec<&str> = Vec::new();
        let mut upgrade: Vec<String> = Vec::new();
        for (name, dependents) in self.entries.iter().filter(|(_, d)| !d.is_empty()) {
            ui::output::warning(format!(
                "Built against the previous {}: {}",
                name,
                dependents.join(", ")
            ));
            for spec in dependents {
                let (dependent, _) = parse_package_spec(spec);
                if registry.get(spec).is_some() {
                    if !rebuild.contains(&spec.as_str()) {
                        rebuild.push(spec);
                    }
                } else if registry.get(&dependent).is_some() && !upgrade.contains(&dependent) {
                    upgrade.push(dependent);
                }
            }
        }
        if !rebuild.is_empty() {
            ui::output::detail(format!(
                "If they stop working, rebuild them:  tsi install --force {}",
                rebuild.join(" ")
            ));
        }
        if !upgrade.is_empty() {
            ui::output::detail(format!(
                "No definition for the installed version, so upgrade:  tsi upgrade {}",
                upgrade.join(" ")
            ));
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn write_protected_trees_are_removed() {
        let t = tempfile::tempdir().unwrap();
        let tree = t.path().join("tree");
        std::fs::create_dir_all(tree.join("mod/pkg")).unwrap();
        std::fs::write(tree.join("mod/pkg/file"), "x").unwrap();
        for dir in ["mod/pkg", "mod"] {
            std::fs::set_permissions(tree.join(dir), std::fs::Permissions::from_mode(0o555))
                .unwrap();
        }
        remove_read_only(&tree).unwrap();
        assert!(!tree.exists());
    }
}
