use crate::core::config::Config;
use crate::core::database::Database;
use crate::core::lockfile::{verify_entry, LockFile};
use crate::core::package::Package;
use crate::core::registry::Registry;
use crate::core::resolver;
use crate::ops::plan::{self, ExecuteOptions, StaleDependents};
use crate::ui;
use anyhow::Result;
use clap::Args;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Args)]
pub struct InstallArgs {
    /// One or more package names or specs (e.g. `llvm@21.1.8`, `grpc`, `mariadb`)
    #[arg(required_unless_present = "locked", conflicts_with = "locked")]
    pub packages: Vec<String>,
    #[arg(long)]
    pub force: bool,
    #[arg(long)]
    pub prefix: Option<String>,
    /// Show full build output (default: compact, one line per step)
    #[arg(long)]
    pub verbose: bool,
    /// Install exactly the versions in a lock file written by `tsi lock`
    #[arg(
        long,
        value_name = "PATH",
        num_args = 0..=1,
        default_missing_value = "tsi.lock"
    )]
    pub locked: Option<PathBuf>,
    /// Show what would be built, in order, and change nothing
    #[arg(long)]
    pub dry_run: bool,
}

struct Ctx<'a> {
    prefix: &'a Path,
    config: &'a Config,
    registry: &'a Registry,
    force: bool,
    verbose: bool,
}

pub fn run(args: InstallArgs) -> Result<()> {
    let (prefix, packages_dir) = crate::cli::resolve_packages_dir(args.prefix.as_deref())?;
    // A dry run only reads, so it also works while another install is running.
    let _guard = if args.dry_run {
        None
    } else {
        Some(crate::ops::install_lock::acquire_install_lock(&prefix)?)
    };
    let db_dir = prefix.join("db");

    let config = Config::load(&prefix);
    let registry = Registry::load_from_dir(&packages_dir)?;
    let mut db = Database::new(&db_dir)?;

    let specs: Vec<String> = match &args.locked {
        Some(path) => locked_specs(path, &registry, &db, args.force)?,
        None => args.packages.clone(),
    };

    if args.dry_run {
        return dry_run(&specs, &registry, &db, args.force);
    }

    let ctx = Ctx {
        prefix: &prefix,
        config: &config,
        registry: &registry,
        force: args.force,
        verbose: args.verbose,
    };
    let mut total_installed = 0usize;
    let mut last_pkg: Option<(String, String)> = None;
    let mut stale = StaleDependents::default();
    let result: Result<()> = specs.iter().try_for_each(|spec| {
        total_installed += install_spec(&ctx, spec, &mut db, &mut last_pkg, &mut stale)?;
        Ok(())
    });
    // Also after a failure: the versions replaced before it stay replaced.
    stale.report(&registry);
    result?;

    ui::output::section("Summary");
    ui::output::detail(format!(
        "{} package build(s) completed successfully.",
        total_installed
    ));
    if let Some((name, version)) = last_pkg {
        ui::output::detail(format!("Last installed: {} {}.", name, version));
    }
    let bin_dir = prefix.join("install").join("bin");
    if total_installed > 0 && !on_path(&bin_dir) {
        ui::output::info(format!(
            "{} is not on your PATH. Add it to run installed programs:  export PATH=\"{}:$PATH\"",
            bin_dir.display(),
            bin_dir.display()
        ));
    }

    Ok(())
}

/// Validates a lock file against the current definitions and returns the
/// `name@version` specs still to install, in dependency order. Fails before
/// anything is built if any entry no longer matches.
fn locked_specs(
    path: &Path,
    registry: &Registry,
    db: &Database,
    force: bool,
) -> Result<Vec<String>> {
    let lock = LockFile::load(path)?;

    for e in &lock.packages {
        if e.sha256.is_none() && e.source_type != "none" && e.rev.is_none() {
            ui::output::warning(format!(
                "{} {}: lock entry has no sha256; the download cannot be verified",
                e.name, e.version
            ));
        }
    }

    let pending: Vec<_> = lock
        .packages
        .iter()
        .filter(|e| {
            force || db.get(&e.name).map(|i| i.version.as_str()) != Some(e.version.as_str())
        })
        .collect();

    let problems: Vec<String> = pending
        .iter()
        .flat_map(|e| verify_entry(e, registry))
        .collect();
    if !problems.is_empty() {
        for p in &problems {
            ui::output::error(p);
        }
        anyhow::bail!(
            "{} lock mismatch(es) in {}; nothing was installed",
            problems.len(),
            path.display()
        );
    }

    let defs: Vec<Package> = pending
        .iter()
        .filter_map(|e| registry.get(&e.spec()).cloned())
        .collect();
    plan::ensure_supported(&defs)?;
    if defs.is_empty() {
        ui::output::section("Everything in the lock file is already installed");
    }
    Ok(resolver::get_build_order(&defs)
        .iter()
        .map(|p| p.spec())
        .collect())
}

/// Resolves one spec plus its missing dependencies and builds them.
/// Returns the number of packages built.
fn install_spec(
    ctx: &Ctx,
    spec: &str,
    db: &mut Database,
    last_pkg: &mut Option<(String, String)>,
    stale: &mut StaleDependents,
) -> Result<usize> {
    let mut installed = db.installed_set();
    let (root_name, root_version) = crate::core::package::parse_package_spec(spec);
    // Explicit version differing from the installed one: build the requested
    // version beside it and remove the old one only after success (like upgrade).
    let mut replace_old: Option<std::path::PathBuf> = None;
    if let Some(old) = db.get(&root_name) {
        if replaces_installed(root_version.as_deref(), &old.version) {
            ui::output::section(format!(
                "Replacing installed {} {} with {}",
                root_name,
                old.version,
                root_version.as_deref().unwrap_or_default()
            ));
            replace_old = Some(std::path::PathBuf::from(&old.install_path));
            installed.remove(&root_name);
        }
    }
    if ctx.force {
        installed.remove(&root_name);
    }

    let order = plan::plan(ctx.registry, spec, &installed)?;

    if order.is_empty() {
        ui::output::section(format!("Nothing to install for {}", spec));
        return Ok(0);
    }

    ui::output::section(format!("Resolving dependencies for {}...", spec));
    ui::output::section(format!(
        "Installing {} packages: {}",
        order.len(),
        order
            .iter()
            .map(|p| p.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    ));

    plan::execute(
        &order,
        db,
        &ExecuteOptions {
            prefix: ctx.prefix,
            config: ctx.config,
            force: ctx.force,
            rebuild: ctx.force,
            verbose: ctx.verbose,
        },
    )?;
    stale.built(&order);
    if let Some(p) = order.last() {
        *last_pkg = Some((p.name.clone(), p.version.clone()));
    }
    if let Some(old_path) = replace_old {
        crate::ops::uninstall::remove_old_install(&old_path, ctx.prefix)?;
        stale.replaced(&root_name, db, ctx.registry);
    }
    Ok(order.len())
}

/// Prints the packages the given specs would build. Later specs see the earlier
/// ones as installed, exactly as a real run would.
fn dry_run(specs: &[String], registry: &Registry, db: &Database, force: bool) -> Result<()> {
    let mut versions: HashMap<String, String> = db
        .list()
        .iter()
        .map(|i| (i.name.clone(), i.version.clone()))
        .collect();
    let mut total = 0usize;
    for spec in specs {
        let (name, version) = crate::core::package::parse_package_spec(spec);
        let mut installed: HashSet<String> = versions.keys().cloned().collect();
        let old = versions.get(&name);
        if force || old.is_some_and(|old| replaces_installed(version.as_deref(), old)) {
            installed.remove(&name);
        }
        for pkg in plan::plan(registry, spec, &installed)? {
            if total == 0 {
                ui::output::section("Would build, in this order:");
            }
            let mut notes = Vec::new();
            if let Some(old) = versions.get(&pkg.name) {
                notes.push(format!("replaces {old}"));
            }
            if pkg.source.is_unverified_download() {
                notes.push("no checksum".to_string());
            }
            let notes = if notes.is_empty() {
                String::new()
            } else {
                format!("  ({})", notes.join(", "))
            };
            println!("{}{}", pkg.spec(), notes);
            versions.insert(pkg.name, pkg.version);
            total += 1;
        }
    }
    if total == 0 {
        ui::output::section("Nothing to install");
    }
    Ok(())
}

/// True when the spec names an explicit version that differs from the installed one.
fn replaces_installed(spec_version: Option<&str>, installed_version: &str) -> bool {
    matches!(spec_version, Some(v) if v != installed_version)
}

/// True when `dir` is one of the entries of `PATH`.
fn on_path(dir: &std::path::Path) -> bool {
    let canon = |p: &std::path::Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let want = canon(dir);
    std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).any(|p| canon(&p) == want))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::replaces_installed;

    #[test]
    fn replace_decision() {
        assert!(replaces_installed(Some("2.0"), "1.0"));
        assert!(!replaces_installed(Some("1.0"), "1.0"));
        assert!(!replaces_installed(None, "1.0"));
    }
}
