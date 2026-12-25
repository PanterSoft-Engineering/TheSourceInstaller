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
use crate::ops::cache::{undeclared_libraries, Cache};
use crate::ops::install::install_package;
use crate::ops::link;
use crate::ui;
use anyhow::Result;
use std::collections::HashSet;
use std::path::Path;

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
    pub force: bool,
    pub verbose: bool,
}

/// Fetches, builds, links and records every package of a plan, in order.
pub fn execute(packages: &[Package], db: &mut Database, opts: &ExecuteOptions) -> Result<()> {
    let cache = opts.config.cache_dir().map(|dir| Cache::new(&dir));
    for pkg in packages {
        // Checked per package: the toolchain may become complete along the way.
        let isolated = opts.config.strict_isolation
            && bootstrap::is_bootstrap_complete(db)
            && !bootstrap::is_bootstrap_package(&pkg.name);

        let is_meta = pkg.build_system == "meta";
        let id = identity::of(pkg, db, opts.prefix, isolated);
        if let (Some(cache), Ok(id), false) = (&cache, &id, is_meta || opts.force) {
            if restore(cache, pkg, id, db, opts.prefix)? {
                ui::output::section(format!("Restored {} {} from cache", pkg.name, pkg.version));
                continue;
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
        install_package(pkg, opts.prefix, db, opts.force, isolated, opts.verbose)?;
        db.set_build_id(&pkg.name, id.as_ref().ok().map(|i| i.hash.clone()))?;
        if let (Some(cache), false) = (&cache, is_meta) {
            store(cache, pkg, &id, db, opts);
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

/// Installs `pkg` from the cache. A cache that cannot be read is a missing
/// convenience, not a reason to fail: the package is then built.
fn restore(
    cache: &Cache,
    pkg: &Package,
    id: &Identity,
    db: &mut Database,
    prefix: &Path,
) -> Result<bool> {
    let install = prefix.join("install");
    let install_dir = install.join(format!("{}-{}", pkg.name, pkg.version));
    match cache.restore(pkg, id, &install_dir) {
        Ok(true) => {}
        Ok(false) => return Ok(false),
        Err(e) => {
            ui::output::warning(format!("Cannot use the cached {}: {e:#}", pkg.spec()));
            return Ok(false);
        }
    }
    link::create_symlinks(&install_dir, &install)?;
    let deps: Vec<String> = pkg
        .dependencies
        .iter()
        .chain(&pkg.build_dependencies)
        .cloned()
        .collect();
    db.add(&pkg.name, &pkg.version, &install_dir, &deps)?;
    db.set_build_id(&pkg.name, Some(id.hash.clone()))?;
    Ok(true)
}

/// Adds a finished build to the cache, or says why it stays out.
fn store(
    cache: &Cache,
    pkg: &Package,
    id: &Result<Identity, String>,
    db: &Database,
    opts: &ExecuteOptions,
) {
    let install_dir = opts
        .prefix
        .join("install")
        .join(format!("{}-{}", pkg.name, pkg.version));
    let problem = match id {
        Err(reason) => Some(reason.clone()),
        Ok(id) => {
            let undeclared = undeclared_libraries(pkg, &install_dir, db);
            if undeclared.is_empty() {
                cache
                    .store(pkg, id, &install_dir, opts.force)
                    .err()
                    .map(|e| format!("{e:#}"))
            } else {
                Some(format!(
                    "it uses libraries of packages it does not declare: {}",
                    undeclared.join(", ")
                ))
            }
        }
    };
    if let Some(problem) = problem {
        ui::output::warning(format!("Not cached: {}: {problem}", pkg.spec()));
    }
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
            deps.iter().any(|d| d == name)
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
