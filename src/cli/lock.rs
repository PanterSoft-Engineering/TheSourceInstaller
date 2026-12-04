use crate::core::database::Database;
use crate::core::lockfile::LockFile;
use crate::core::registry::Registry;
use crate::ui;
use anyhow::{Context, Result};
use clap::Args;
use std::path::PathBuf;

#[derive(Args)]
pub struct LockArgs {
    /// Where to write the lock file
    #[arg(long, value_name = "PATH", default_value = "tsi.lock")]
    pub output: PathBuf,
    #[arg(long)]
    pub prefix: Option<String>,
}

pub fn run(args: LockArgs) -> Result<()> {
    let (prefix, packages_dir) = crate::cli::resolve_packages_dir(args.prefix.as_deref())?;
    let registry = Registry::load_from_dir(&packages_dir)?;
    let db = Database::new(&prefix.join("db"))?;

    let lock = LockFile::from_installed(&db, &registry);
    for e in &lock.packages {
        if e.source_type == "unknown" {
            ui::output::warning(format!(
                "{}: no package definition for {}; source not recorded",
                e.name, e.version
            ));
        } else if e.sha256.is_none() && e.source_type != "git" && e.source_type != "none" {
            ui::output::warning(format!("{}: definition has no sha256", e.name));
        }
    }
    std::fs::write(&args.output, lock.to_toml()?)
        .with_context(|| format!("Failed to write {}", args.output.display()))?;
    ui::output::success(format!(
        "Locked {} package(s) in {}",
        lock.packages.len(),
        args.output.display()
    ));
    Ok(())
}
