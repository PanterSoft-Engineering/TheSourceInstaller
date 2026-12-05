use crate::core::bootstrap;
use crate::core::config::Config;
use crate::core::database::Database;
use crate::core::registry::Registry;
use crate::core::resolver;
use crate::ops::install as ops_install;
use crate::ui;
use anyhow::Result;
use clap::Args;
#[derive(Args)]
pub struct InstallArgs {
    /// One or more package names or specs (e.g. `llvm@21.1.8`, `grpc`, `mariadb`)
    #[arg(required = true)]
    pub packages: Vec<String>,
    #[arg(long)]
    pub force: bool,
    #[arg(long)]
    pub prefix: Option<String>,
    /// Show full build output (default: compact, one line per step)
    #[arg(long)]
    pub verbose: bool,
}

pub fn run(args: InstallArgs) -> Result<()> {
    let (prefix, packages_dir) = crate::cli::resolve_packages_dir(args.prefix.as_deref())?;
    let _guard = crate::ops::install_lock::acquire_install_lock(&prefix)?;
    let db_dir = prefix.join("db");

    let config = Config::load(&prefix);
    let registry = Registry::load_from_dir(&packages_dir)?;
    let mut db = Database::new(&db_dir)?;

    let mut total_installed = 0usize;
    let mut last_pkg: Option<(String, String)> = None;

    for spec in &args.packages {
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
        if args.force {
            installed.remove(&root_name);
        }

        let packages = resolver::resolve(&registry, spec, &installed)?;
        let order = resolver::get_build_order(&packages);

        if order.is_empty() {
            ui::output::section(format!("Nothing to install for {}", spec));
            continue;
        }

        // Fail before fetching anything: a platform-restricted package (or dep)
        // would otherwise burn a full source build before erroring out.
        if let Some(bad) = order.iter().find(|p| !p.supports_host()) {
            anyhow::bail!(
                "Unsupported on platform '{}-{}': {} (supported: {})",
                crate::platform::os_name(),
                crate::platform::arch_name(),
                bad.name,
                bad.platforms.join(", ")
            );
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

        for pkg in order.iter() {
            let is_bootstrap_pkg = bootstrap::is_bootstrap_package(&pkg.name);
            let bootstrap_complete = bootstrap::is_bootstrap_complete(&db);
            let isolated = config.strict_isolation && bootstrap_complete && !is_bootstrap_pkg;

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
                let url = pkg.source.url.as_deref().unwrap_or("(git)");
                ui::output::detail(url);

                ui::output::section(format!("Building {} {}", pkg.name, pkg.version));
            }
            ops_install::install_package(
                pkg,
                &prefix,
                &mut db,
                args.force,
                isolated,
                args.verbose,
            )?;
            if !is_meta {
                ui::output::section(format!(
                    "Linking {} {} into {}",
                    pkg.name,
                    pkg.version,
                    prefix.display()
                ));
            }
            total_installed += 1;
            last_pkg = Some((pkg.name.clone(), pkg.version.clone()));
        }
        if let Some(old_path) = replace_old {
            crate::ops::uninstall::remove_old_install(&old_path, &prefix)?;
        }
    }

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
