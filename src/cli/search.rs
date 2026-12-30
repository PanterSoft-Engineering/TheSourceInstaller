use crate::core::registry::Registry;
use crate::ui;
use anyhow::Result;
use clap::Args;
#[derive(Args)]
pub struct SearchArgs {
    pub query: String,
    /// Emit the matches as JSON (for scripts and CI)
    #[arg(long)]
    pub json: bool,
    #[arg(long)]
    pub prefix: Option<String>,
}

pub fn run(args: SearchArgs) -> Result<()> {
    let (_prefix, packages_dir) = crate::cli::resolve_packages_dir(args.prefix.as_deref())?;

    let registry = Registry::load_from_dir(&packages_dir)?;
    let results = registry.search(&args.query);

    if args.json {
        let rows: Vec<_> = results
            .iter()
            .map(|p| {
                serde_json::json!({
                    "name": p.name,
                    "version": p.version,
                    "description": p.description,
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&rows)?);
        return Ok(());
    }

    ui::output::section(format!("Results for \"{}\"", args.query));
    if results.is_empty() {
        ui::output::detail("No matching packages found");
        return Ok(());
    }

    let max_name = results
        .iter()
        .map(|p| p.name.len())
        .max()
        .unwrap_or(0)
        .max(20);
    for pkg in results {
        ui::output::detail(format!(
            "{} {}  {}",
            ui::table::pad_right(&pkg.name, max_name),
            pkg.version,
            pkg.description
        ));
    }

    Ok(())
}
