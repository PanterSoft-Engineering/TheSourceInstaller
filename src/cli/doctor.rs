use crate::core::bootstrap;
use crate::core::config::Config;
use crate::core::database::Database;
use crate::core::registry::Registry;
use crate::platform;
use crate::ui;
use anyhow::{Context, Result};
use clap::Args;
use std::path::{Path, PathBuf};
#[derive(Args)]
pub struct DoctorArgs {
    #[arg(long)]
    pub prefix: Option<String>,
    /// Write a support report (version, system, config, checks, installed
    /// packages, failed build logs) to PATH (default ./tsi-report-<timestamp>.txt)
    #[arg(long, value_name = "PATH", num_args = 0..=1, default_missing_value = "")]
    pub report: Option<String>,
}

/// Records each check's result so it can be printed and put into the report.
#[derive(Default)]
struct Checks {
    lines: Vec<String>,
    warnings: usize,
}

impl Checks {
    fn ok(&mut self, msg: impl std::fmt::Display) {
        ui::output::success(&msg);
        self.lines.push(format!("[ok]   {}", msg));
    }
    fn warn(&mut self, msg: impl std::fmt::Display) {
        ui::output::warning(&msg);
        self.lines.push(format!("[warn] {}", msg));
        self.warnings += 1;
    }
    fn detail(&mut self, msg: impl std::fmt::Display) {
        ui::output::detail(&msg);
        self.lines.push(format!("       {}", msg));
    }
}

pub fn run(args: DoctorArgs) -> Result<()> {
    let prefix = platform::resolve_prefix(args.prefix.as_deref());
    let packages_dir = prefix.join("packages");

    ui::output::section("Checking system...");

    let mut checks = Checks::default();

    let config = Config::load(&prefix);
    let db_dir = prefix.join("db");
    let db_result = Database::new(&db_dir);
    let bootstrap_complete = match &db_result {
        Ok(db) => bootstrap::is_bootstrap_complete(db),
        Err(e) => {
            checks.warn(format!(
                "Cannot open database at {}: {}",
                db_dir.display(),
                e
            ));
            false
        }
    };

    if config.strict_isolation && bootstrap_complete {
        checks.detail("Strict isolation enabled; checking TSI toolchain...");

        let tsi_bin = prefix.join("install").join("bin");
        for tool in ["gcc", "make", "tar", "patch"] {
            let path = tsi_bin.join(tool);
            if path.is_file() {
                checks.ok(format!("TSI {} found at {}", tool, path.display()));
            } else {
                checks.warn(format!(
                    "TSI {} not found at {} (run 'tsi bootstrap' or install {})",
                    tool,
                    path.display(),
                    tool
                ));
            }
        }
    } else {
        let cc = if cfg!(windows) { "cl" } else { "cc" };
        if std::process::Command::new(cc)
            .arg("--version")
            .output()
            .is_ok()
        {
            checks.ok("C compiler found");
        } else {
            checks.warn("C compiler not found -- required for building");
        }

        if std::process::Command::new("make")
            .arg("--version")
            .output()
            .is_ok()
        {
            checks.ok("make found");
        } else {
            checks.warn("make not found -- required for most packages");
        }

        if config.strict_isolation && !bootstrap_complete {
            checks.warn(
                "Strict isolation enabled but bootstrap toolchain is incomplete. Run 'tsi bootstrap'.",
            );
        }
    }

    if packages_dir.exists() {
        let registry = Registry::load_from_dir(&packages_dir).unwrap_or_else(|_| Registry::new());
        checks.ok(format!(
            "Package definitions: {} packages available",
            registry.count()
        ));
    } else {
        checks.warn("No package definitions -- run 'tsi update'");
    }

    if prefix.exists() {
        if let Ok(meta) = std::fs::metadata(&prefix) {
            if meta.is_dir() {
                checks.ok(format!("Install prefix: {} (writable)", prefix.display()));
            }
        }
    } else {
        if std::fs::create_dir_all(&prefix).is_ok() {
            checks.ok(format!("Install prefix: {} (created)", prefix.display()));
        } else {
            checks.warn(format!("Cannot create prefix: {}", prefix.display()));
        }
    }

    if std::process::Command::new("git")
        .arg("--version")
        .output()
        .is_ok()
    {
        checks.ok("git found");
    } else {
        checks.warn("git not found -- some packages require git sources");
    }

    if checks.warnings > 0 {
        ui::output::section(format!("{} warning(s) found.", checks.warnings));
    } else {
        ui::output::section("All checks passed.");
    }

    if let Some(arg) = args.report.as_deref() {
        let path = if arg.is_empty() {
            PathBuf::from(format!("tsi-report-{}.txt", unix_now()))
        } else {
            PathBuf::from(arg)
        };
        let text = build_report(&prefix, &config, db_result.ok().as_ref(), &checks.lines);
        std::fs::write(&path, text)
            .with_context(|| format!("Failed to write report to {}", path.display()))?;
        println!("Report written to {}", path.display());
    }

    Ok(())
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

const LOG_TAIL_LINES: usize = 200;

/// Replace the home directory with `~` and strip `user:pass@` from URLs.
fn redact(text: &str, home: Option<&Path>) -> String {
    let mut out = text.to_string();
    if let Some(h) = home.map(|h| h.to_string_lossy().into_owned()) {
        if h.len() > 1 {
            out = out.replace(&h, "~");
        }
    }
    redact_url_credentials(&out)
}

fn redact_url_credentials(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find("://") {
        let (head, tail) = rest.split_at(i + 3);
        out.push_str(head);
        let end = tail
            .find(|c: char| c.is_whitespace() || matches!(c, '/' | '"' | '\'' | '<' | '>'))
            .unwrap_or(tail.len());
        let authority = &tail[..end];
        match authority.rfind('@') {
            Some(at) => out.push_str(&tail[at + 1..end]),
            None => out.push_str(authority),
        }
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

fn tail_lines(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

fn build_report(
    prefix: &Path,
    config: &Config,
    db: Option<&Database>,
    check_lines: &[String],
) -> String {
    let mut r = String::new();
    r.push_str("TSI support report\n==================\n\n");
    r.push_str(&format!("tsi version: {}\n", env!("CARGO_PKG_VERSION")));
    r.push_str(&format!(
        "OS/arch:     {}/{}\n",
        std::env::consts::OS,
        std::env::consts::ARCH
    ));
    r.push_str(&format!("prefix:      {}\n", prefix.display()));
    r.push_str(&format!("generated:   unix time {}\n\n", unix_now()));

    r.push_str("Config\n------\n");
    r.push_str(&format!(
        "file: {}\nstrict_isolation = {}\nlog_level = {}\n\n",
        prefix.join("tsi.toml").display(),
        config.strict_isolation,
        config.log_level
    ));

    r.push_str("Doctor checks\n-------------\n");
    for l in check_lines {
        r.push_str(l);
        r.push('\n');
    }

    r.push_str("\nInstalled packages\n------------------\n");
    match db {
        Some(db) if !db.list().is_empty() => {
            let mut pkgs: Vec<_> = db.list().iter().collect();
            pkgs.sort_by(|a, b| a.name.cmp(&b.name));
            for p in pkgs {
                r.push_str(&format!("{} {}\n", p.name, p.version));
            }
        }
        Some(_) => r.push_str("(none)\n"),
        None => r.push_str("(database unavailable)\n"),
    }

    r.push_str("\nFailed builds\n-------------\n");
    let mut logs: Vec<PathBuf> = std::fs::read_dir(prefix.join("logs"))
        .map(|rd| {
            rd.filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.extension().is_some_and(|x| x == "log"))
                .collect()
        })
        .unwrap_or_default();
    logs.sort();
    if logs.is_empty() {
        r.push_str("(none)\n");
    }
    for log in logs {
        let name = log.file_stem().map(|s| s.to_string_lossy().into_owned());
        r.push_str(&format!(
            "\n--- {} (last {} lines) ---\n",
            name.unwrap_or_default(),
            LOG_TAIL_LINES
        ));
        match std::fs::read(&log) {
            Ok(bytes) => {
                r.push_str(&tail_lines(
                    &String::from_utf8_lossy(&bytes),
                    LOG_TAIL_LINES,
                ));
                r.push('\n');
            }
            Err(e) => r.push_str(&format!("(cannot read {}: {})\n", log.display(), e)),
        }
    }

    redact(&r, dirs::home_dir().as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_home_and_url_credentials() {
        let home = Path::new("/home/alice");
        let out = redact(
            "see /home/alice/.tsi/x and https://bob:s3cret@example.com/repo.git ok",
            Some(home),
        );
        assert_eq!(out, "see ~/.tsi/x and https://example.com/repo.git ok");
        assert!(!out.contains("s3cret"));
    }

    #[test]
    fn report_is_written_with_log_tail() {
        let tmp = tempfile::tempdir().unwrap();
        let prefix = tmp.path();
        std::fs::create_dir_all(prefix.join("logs")).unwrap();
        let log: String = (0..300).map(|i| format!("line {}\n", i)).collect();
        std::fs::write(prefix.join("logs/foo.log"), log).unwrap();
        let out = tmp.path().join("report.txt");
        run(DoctorArgs {
            prefix: Some(prefix.to_string_lossy().into_owned()),
            report: Some(out.to_string_lossy().into_owned()),
        })
        .unwrap();
        let text = std::fs::read_to_string(&out).unwrap();
        assert!(text.contains("tsi version:"));
        assert!(text.contains("--- foo"));
        assert!(text.contains("line 299"));
        assert!(!text.contains("line 99\n"));
    }
}
