use crate::core::bootstrap;
use crate::core::config::Config;
use crate::core::database::{Database, PreviousVersion};
use crate::core::registry::Registry;
use crate::core::resolver;
use crate::ops::install as ops_install;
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
    let db_dir = prefix.join("db");

    let config = Config::load(&prefix);
    let registry = Registry::load_from_dir(&packages_dir)?;
    let db = Database::new(&db_dir)?;

    let to_upgrade: Vec<String> = if args.packages.is_empty() {
        db.list().iter().map(|p| p.name.clone()).collect()
    } else {
        args.packages.clone()
    };

    if to_upgrade.is_empty() {
        ui::output::section("Nothing to upgrade");
        return Ok(());
    }

    for name in &to_upgrade {
        if let Some(installed) = db.get(name) {
            if let Some(latest) = registry.get(name) {
                if latest.version != installed.version {
                    ui::output::section(format!(
                        "Upgrading {} from {} to {}",
                        name, installed.version, latest.version
                    ));
                    let mut db_mut = Database::new(&db_dir)?;
                    // Install dirs are versioned (name-version), so the new version builds
                    // beside the old one. The old one is removed only once the new one is
                    // linked and recorded; a failed build leaves it installed and linked.
                    let old_install_path = std::path::PathBuf::from(&installed.install_path);
                    let old_version = installed.version.clone();
                    let mut installed_set = db_mut.installed_set();
                    installed_set.remove(name);
                    let packages = resolver::resolve(
                        &registry,
                        &format!("{}@{}", name, latest.version),
                        &installed_set,
                    )?;
                    let order = resolver::get_build_order(&packages);
                    for pkg in &order {
                        let is_bootstrap_pkg = bootstrap::is_bootstrap_package(&pkg.name);
                        let bootstrap_complete = bootstrap::is_bootstrap_complete(&db_mut);
                        let isolated =
                            config.strict_isolation && bootstrap_complete && !is_bootstrap_pkg;

                        ops_install::install_package(
                            pkg,
                            &prefix,
                            &mut db_mut,
                            true,
                            isolated,
                            args.verbose,
                        )?;
                    }
                    // Keep the replaced version on disk, unlinked, for `tsi rollback`.
                    crate::ops::rollback::keep_old_install(
                        name,
                        PreviousVersion {
                            version: old_version,
                            install_path: old_install_path.to_string_lossy().to_string(),
                        },
                        &prefix,
                        &mut db_mut,
                    )?;
                } else {
                    ui::output::detail(format!(
                        "{} {} is already up to date",
                        name, installed.version
                    ));
                }
            }
        } else {
            ui::output::warning(format!("{} is not installed", name));
        }
    }

    Ok(())
}
