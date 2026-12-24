use crate::ops::env::{dev_env, export_line};
use crate::platform;
use anyhow::Result;
use clap::Args;

#[derive(Args)]
pub struct EnvArgs {
    /// Emit the variables as a JSON object
    #[arg(long)]
    pub json: bool,
    #[arg(long)]
    pub prefix: Option<String>,
}

pub fn run(args: EnvArgs) -> Result<()> {
    let prefix = std::path::absolute(platform::resolve_prefix(args.prefix.as_deref()))?;
    let env = dev_env(&prefix, |k| std::env::var(k).ok());
    if args.json {
        let map: std::collections::BTreeMap<_, _> = env.into_iter().collect();
        println!("{}", serde_json::to_string_pretty(&map)?);
    } else {
        for (key, value) in env {
            println!("{}", export_line(key, &value));
        }
    }
    Ok(())
}
