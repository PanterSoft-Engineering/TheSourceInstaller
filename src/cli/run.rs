use crate::ops::env::dev_env;
use crate::platform;
use anyhow::{Context, Result};
use clap::Args;
use std::process::Command;

#[derive(Args)]
pub struct RunArgs {
    #[arg(long)]
    pub prefix: Option<String>,
    /// The command and its arguments
    #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
    pub command: Vec<String>,
}

/// Runs the command and exits with its status, so scripts see the real result.
pub fn run(args: RunArgs) -> Result<()> {
    let prefix = std::path::absolute(platform::resolve_prefix(args.prefix.as_deref()))?;
    let (program, rest) = args.command.split_first().context("No command given")?;
    let mut cmd = Command::new(program);
    cmd.args(rest)
        .envs(dev_env(&prefix, |k| std::env::var(k).ok()));

    #[cfg(unix)]
    {
        // Replace this process: signals and the exit status then need no relaying.
        use std::os::unix::process::CommandExt;
        Err(cmd.exec()).with_context(|| format!("Cannot run {program}"))
    }
    #[cfg(not(unix))]
    {
        let status = cmd
            .status()
            .with_context(|| format!("Cannot run {program}"))?;
        std::process::exit(status.code().unwrap_or(1))
    }
}
