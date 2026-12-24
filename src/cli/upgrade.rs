use crate::core::config::Config;
use crate::core::database::{Database, PreviousVersion};
use crate::core::package::Package;
use crate::core::registry::Registry;
use crate::core::resolver;
use crate::ops::plan::{self, ExecuteOptions};
use crate::ui;
use anyhow::Result;
use clap::Args;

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
        match registry.get(name) {
            Some(latest) if latest.version != installed.version => outdated.push(latest.clone()),
            Some(_) => ui::output::detail(format!(
                "{} {} is already up to date",
                name, installed.version
            )),
            None => {}
        }
    }

    // Libraries before the packages that use them, so those link against the new
    // version instead of the one about to be replaced.
    let mut stale: Vec<(String, Vec<String>)> = Vec::new();
    for latest in resolver::get_build_order(&outdated) {
        let name = &latest.name;
        let Some(old) = db.get(name).cloned() else {
            continue;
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
        let order = plan::plan(&registry, &latest.spec(), &installed)?;
        plan::execute(
            &order,
            &mut db,
            &ExecuteOptions {
                prefix: &prefix,
                config: &config,
                force: true,
                verbose: args.verbose,
            },
        )?;
        // Keep the replaced version on disk, unlinked, for `tsi rollback`.
        crate::ops::rollback::keep_old_install(
            name,
            PreviousVersion {
                version: old.version,
                install_path: old.install_path,
            },
            &prefix,
            &mut db,
        )?;
        // A package built from here on links against the new version.
        for (_, dependents) in &mut stale {
            dependents.retain(|d| !order.iter().any(|p| d.starts_with(&format!("{}@", p.name))));
        }
        stale.push((name.clone(), plan::runtime_dependents(name, &db, &registry)));
    }
    for (name, dependents) in &stale {
        plan::warn_stale_dependents(name, dependents);
    }

    Ok(())
}
