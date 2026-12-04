use crate::core::database::Database;
use crate::platform;
use crate::ui;
use anyhow::Result;
use clap::Args;

#[derive(Args)]
pub struct RollbackArgs {
    /// Package to restore to its previous version
    pub package: String,
    #[arg(long)]
    pub prefix: Option<String>,
}

pub fn run(args: RollbackArgs) -> Result<()> {
    let prefix = platform::resolve_prefix(args.prefix.as_deref());
    let _guard = crate::ops::install_lock::acquire_install_lock(&prefix)?;
    let mut db = Database::new(&prefix.join("db"))?;
    let (from, to) = crate::ops::rollback::rollback_package(&args.package, &prefix, &mut db)?;
    ui::output::detail(format!(
        "{} rolled back from {} to {}",
        args.package, from, to
    ));
    Ok(())
}
