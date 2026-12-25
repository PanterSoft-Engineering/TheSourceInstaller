use crate::ops::env::{dev_env, export_line};
use crate::platform;
use anyhow::{Context, Result};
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
    if cfg!(windows) && !args.json {
        // Windows paths hold ';' and 'C:', which a POSIX shell would take apart.
        anyhow::bail!(
            "'tsi env' prints lines for POSIX shells, which would break PATH on Windows. \
             Use 'tsi run <command>', or 'tsi env --json'."
        );
    }
    let prefix = std::path::absolute(platform::resolve_prefix(args.prefix.as_deref()))?;
    // Printed output is text. Failing beats printing a PATH with entries missing.
    let env = dev_env(&prefix, |k| std::env::var_os(k))?
        .into_iter()
        .map(|(key, value)| {
            let value = value.into_string().ok().with_context(|| {
                format!("{key} is not valid UTF-8 and cannot be printed; use 'tsi run' instead")
            })?;
            Ok((key, value))
        })
        .collect::<Result<Vec<_>>>()?;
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
