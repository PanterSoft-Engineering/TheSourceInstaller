use crate::core::registry::Registry;
use crate::ui;
use anyhow::Result;
use clap::Args;
#[derive(Args)]
pub struct InfoArgs {
    pub package: String,
    /// Emit the details as JSON (for scripts and CI)
    #[arg(long)]
    pub json: bool,
    #[arg(long)]
    pub prefix: Option<String>,
}

pub fn run(args: InfoArgs) -> Result<()> {
    let (_prefix, packages_dir) = crate::cli::resolve_packages_dir(args.prefix.as_deref())?;

    let registry = Registry::load_from_dir(&packages_dir)?;
    let pkg = registry
        .get(&args.package)
        .ok_or_else(|| registry.not_found(&args.package))?;
    let versions: Vec<&str> = registry
        .get_versions(&pkg.name)
        .unwrap_or_default()
        .iter()
        .map(|p| p.version.as_str())
        .collect();

    if args.json {
        let details = serde_json::json!({
            "name": pkg.name,
            "version": pkg.version,
            "versions": versions,
            "description": pkg.description,
            "build_system": pkg.build_system,
            "source": pkg.source,
            "dependencies": pkg.dependencies,
            "build_dependencies": pkg.build_dependencies,
            "platforms": pkg.platforms,
            "supports_host": pkg.supports_host(),
        });
        println!("{}", serde_json::to_string_pretty(&details)?);
        return Ok(());
    }

    ui::output::section(format!("{} {}", pkg.name, pkg.version));
    ui::output::detail(format!("Description: {}", pkg.description));
    ui::output::detail(format!("Build system: {}", pkg.build_system));
    if let Some(url) = &pkg.source.url {
        ui::output::detail(format!("Source: {}", url));
    }
    ui::output::detail(format!("Available versions: {}", versions.join(", ")));
    if !pkg.dependencies.is_empty() {
        ui::output::detail(format!("Dependencies: {}", pkg.dependencies.join(", ")));
    }
    if !pkg.build_dependencies.is_empty() {
        ui::output::detail(format!(
            "Build dependencies: {}",
            pkg.build_dependencies.join(", ")
        ));
    }
    if !pkg.platforms.is_empty() {
        ui::output::detail(format!(
            "Platforms: {}{}",
            pkg.platforms.join(", "),
            if pkg.supports_host() {
                ""
            } else {
                " (not this host)"
            }
        ));
    }

    Ok(())
}
