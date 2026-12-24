//! The environment that makes installed packages usable from outside TSI: what
//! `tsi env` prints and `tsi run` sets.

use crate::ops::build::default_ldflags;
use std::path::Path;

/// Variables to set for `prefix`, each merged with the caller's current value
/// (`current` looks one up). Applying the result twice changes nothing.
///
/// LD_LIBRARY_PATH is left out on purpose: it would redirect the libraries of
/// every system program started from that shell. The rpath in LDFLAGS makes what
/// the user links find its libraries without it.
pub fn dev_env(
    prefix: &Path,
    current: impl Fn(&str) -> Option<String>,
) -> Vec<(&'static str, String)> {
    let install = prefix.join("install");
    let lib = install.join("lib");
    let include = install.join("include");
    let show = |p: std::path::PathBuf| p.to_string_lossy().to_string();

    let paths = [
        ("PATH", vec![show(install.join("bin"))]),
        (
            "PKG_CONFIG_PATH",
            vec![
                show(lib.join("pkgconfig")),
                show(install.join("share").join("pkgconfig")),
            ],
        ),
        ("CMAKE_PREFIX_PATH", vec![show(install.clone())]),
    ];
    let flags = [
        // Plain -I, unlike TSI's own builds, which on macOS rank prefix headers
        // below the SDK's: that would compile a project against Apple's zlib.h
        // while linking the installed zlib.
        ("CPPFLAGS", format!("-I{}", include.display())),
        ("LDFLAGS", default_ldflags(&lib)),
    ];

    let mut env = Vec::new();
    for (key, ours) in paths {
        env.push((key, prepend_paths(ours, current(key).as_deref())));
    }
    for (key, ours) in flags {
        let value = match current(key).filter(|v| !v.trim().is_empty()) {
            Some(cur) if cur.contains(&ours) => cur,
            Some(cur) => format!("{ours} {cur}"),
            None => ours,
        };
        env.push((key, value));
    }
    env
}

fn prepend_paths(mut entries: Vec<String>, current: Option<&str>) -> String {
    let sep = if cfg!(windows) { ';' } else { ':' };
    for e in current.unwrap_or_default().split(sep) {
        if !e.is_empty() && !entries.iter().any(|have| have == e) {
            entries.push(e.to_string());
        }
    }
    entries.join(&sep.to_string())
}

/// `export KEY='value'`, which sh, bash, zsh and fish all accept.
pub fn export_line(key: &str, value: &str) -> String {
    format!("export {}='{}'", key, value.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn keeps_the_callers_values_and_is_idempotent() {
        let sep = if cfg!(windows) { ";" } else { ":" };
        let start: HashMap<&str, String> = HashMap::from([
            ("PATH", format!("/usr/bin{sep}/bin")),
            ("LDFLAGS", "-Lmine".to_string()),
        ]);
        let prefix = Path::new("/p");
        let once: HashMap<_, _> = dev_env(prefix, |k| start.get(k).cloned())
            .into_iter()
            .collect();
        assert!(once["PATH"].ends_with(&format!("{sep}/usr/bin{sep}/bin")));
        assert!(once["LDFLAGS"].ends_with(" -Lmine"));
        assert!(!once.contains_key("LD_LIBRARY_PATH"));
        // Installed headers win over the system's, matching the linked library.
        assert!(once["CPPFLAGS"].starts_with("-I"), "{}", once["CPPFLAGS"]);

        let twice: HashMap<_, _> = dev_env(prefix, |k| once.get(k).cloned())
            .into_iter()
            .collect();
        assert_eq!(once, twice);
    }

    #[test]
    fn export_line_survives_quotes_and_spaces() {
        assert_eq!(export_line("A", "it's x"), r"export A='it'\''s x'");
    }
}
