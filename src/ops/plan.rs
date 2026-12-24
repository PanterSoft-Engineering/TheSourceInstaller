//! The one path from "the user wants these packages" to finished builds.
//!
//! `install`, `upgrade` and `bootstrap` all go through `plan` (decide what to
//! build, in which order, without touching the disk) and `execute` (do it), so a
//! rule added here holds for every command. `install --dry-run` is `plan` alone.

use crate::core::bootstrap;
use crate::core::config::Config;
use crate::core::database::Database;
use crate::core::package::Package;
use crate::core::registry::Registry;
use crate::core::resolver;
use crate::ops::install::install_package;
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
    for pkg in packages {
        // Checked per package: the toolchain may become complete along the way.
        let isolated = opts.config.strict_isolation
            && bootstrap::is_bootstrap_complete(db)
            && !bootstrap::is_bootstrap_package(&pkg.name);

        let is_meta = pkg.build_system == "meta";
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

/// Tells the user which packages were linked against a version that is gone.
pub fn warn_stale_dependents(replaced: &str, stale: &[String]) {
    if stale.is_empty() {
        return;
    }
    ui::output::warning(format!(
        "Built against the previous {}: {}",
        replaced,
        stale.join(", ")
    ));
    ui::output::detail(format!(
        "If they stop working, rebuild them:  tsi install --force {}",
        stale.join(" ")
    ));
}
