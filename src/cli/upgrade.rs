use crate::core::config::Config;
use crate::core::database::{Database, PreviousVersion};
use crate::core::package::{parse_package_spec, Package};
use crate::core::registry::Registry;
use crate::ops::plan::{self, ExecuteOptions, StaleDependents};
use crate::ui;
use anyhow::Result;
use clap::Args;
use std::collections::HashSet;

#[derive(Args)]
pub struct UpgradeArgs {
    pub packages: Vec<String>,
    #[arg(long)]
    pub prefix: Option<String>,
    /// Show full build output (default: compact, one line per step)
    #[arg(long)]
    pub verbose: bool,
}

pub fn run(args: UpgradeArgs) -> Result<()> {
    let (prefix, packages_dir) = crate::cli::resolve_packages_dir(args.prefix.as_deref())?;
    let _guard = crate::ops::install_lock::acquire_install_lock(&prefix)?;

    let config = Config::load(&prefix);
    let registry = Registry::load_from_dir(&packages_dir)?;
    let mut db = Database::new(&prefix.join("db"))?;

    let names: Vec<String> = if args.packages.is_empty() {
        db.list().iter().map(|p| p.name.clone()).collect()
    } else {
        args.packages.clone()
    };
    if names.is_empty() {
        ui::output::section("Nothing to upgrade");
        return Ok(());
    }

    let mut outdated: Vec<Package> = Vec::new();
    for name in &names {
        let Some(installed) = db.get(name) else {
            ui::output::warning(format!("{} is not installed", name));
            continue;
        };
        // The newest version this machine can build; a newer one for other
        // platforms must not stop the upgrade of everything else.
        let versions = registry.get_versions(name).unwrap_or_default();
        match versions.iter().find(|p| p.supports_host()) {
            Some(latest) if latest.version != installed.version => outdated.push(latest.clone()),
            Some(_) => ui::output::detail(format!(
                "{} {} is already up to date",
                name, installed.version
            )),
            None if versions.is_empty() => {}
            None => ui::output::warning(format!(
                "{} has no version for this platform; keeping {}",
                name, installed.version
            )),
        }
    }

    let mut stale = StaleDependents::default();
    let result = upgrade_order(&outdated, &registry)
        .into_iter()
        .try_for_each(|latest| {
            upgrade_one(
                latest,
                &registry,
                &mut db,
                &ExecuteOptions {
                    prefix: &prefix,
                    config: &config,
                    force: true,
                    rebuild: false,
                    verbose: args.verbose,
                },
                &mut stale,
            )
        });
    // Also after a failure: the libraries replaced before it stay replaced.
    stale.report(&registry);
    result
}

/// Libraries before the packages that use them, so those link against the new
/// version instead of the one about to be replaced. Follows dependencies through
/// packages that are up to date themselves.
fn upgrade_order<'a>(outdated: &'a [Package], registry: &Registry) -> Vec<&'a Package> {
    fn visit<'a>(
        spec: &str,
        outdated: &'a [Package],
        registry: &Registry,
        seen: &mut HashSet<String>,
        order: &mut Vec<&'a Package>,
    ) {
        let (name, _) = parse_package_spec(spec);
        if !seen.insert(name.clone()) {
            return;
        }
        if let Some(def) = registry.get(spec) {
            for dep in def.dependencies.iter().chain(&def.build_dependencies) {
                visit(dep, outdated, registry, seen, order);
            }
        }
        order.extend(outdated.iter().find(|p| p.name == name));
    }
    let mut seen = HashSet::new();
    let mut order = Vec::new();
    for pkg in outdated {
        visit(&pkg.name, outdated, registry, &mut seen, &mut order);
    }
    order
}

fn upgrade_one(
    latest: &Package,
    registry: &Registry,
    db: &mut Database,
    opts: &ExecuteOptions,
    stale: &mut StaleDependents,
) -> Result<()> {
    let name = &latest.name;
    let Some(old) = db.get(name).cloned() else {
        return Ok(());
    };
    ui::output::section(format!(
        "Upgrading {} from {} to {}",
        name, old.version, latest.version
    ));
    // Install dirs are versioned (name-version), so the new version builds
    // beside the old one. The old one is removed only once the new one is
    // linked and recorded; a failed build leaves it installed and linked.
    let mut installed = db.installed_set();
    installed.remove(name);
    let order = plan::plan(registry, &latest.spec(), &installed)?;
    plan::execute(&order, db, opts)?;
    stale.built(&order);
    stale.replaced(name, db, registry);
    // Keep the replaced version on disk, unlinked, for `tsi rollback`.
    crate::ops::rollback::keep_old_install(
        name,
        PreviousVersion {
            version: old.version,
            install_path: old.install_path,
            build_id: old.build_id,
            dependencies: Some(old.dependencies),
        },
        opts.prefix,
        db,
    )
}
