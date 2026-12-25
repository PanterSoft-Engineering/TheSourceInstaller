//! The environment that makes installed packages usable from outside TSI: what
//! `tsi env` prints and `tsi run` sets.

use crate::ops::build::default_ldflags;
use anyhow::{Context, Result};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Variables to set for `prefix`, each merged with the caller's current value
/// (`current` looks one up). Applying the result twice changes nothing.
///
/// LD_LIBRARY_PATH is left out on purpose: it would redirect the libraries of
/// every system program started from that shell. The rpath in LDFLAGS makes what
/// the user links find its libraries without it.
pub fn dev_env(
    prefix: &Path,
    current: impl Fn(&str) -> Option<OsString>,
) -> Result<Vec<(&'static str, OsString)>> {
    let install = prefix.join("install");
    let lib = install.join("lib");
    let include = install.join("include");

    let paths = [
        ("PATH", vec![install.join("bin")]),
        (
            "PKG_CONFIG_PATH",
            vec![
                lib.join("pkgconfig"),
                install.join("share").join("pkgconfig"),
            ],
        ),
        ("CMAKE_PREFIX_PATH", vec![install.clone()]),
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
        let value = prepend_paths(ours, current(key))
            .with_context(|| format!("Cannot add {} to {key}", prefix.display()))?;
        env.push((key, value));
    }
    for (key, ours) in flags {
        env.push((key, prepend_flags(ours, current(key))));
    }
    Ok(env)
}

fn prepend_paths(mut entries: Vec<PathBuf>, current: Option<OsString>) -> Result<OsString> {
    for e in std::env::split_paths(&current.unwrap_or_default()) {
        if !e.as_os_str().is_empty() && !entries.contains(&e) {
            entries.push(e);
        }
    }
    Ok(std::env::join_paths(entries)?)
}

fn prepend_flags(ours: String, current: Option<OsString>) -> OsString {
    let Some(current) = current.filter(|c| !c.is_empty()) else {
        return ours.into();
    };
    // Whole flags only: `-I<prefix>/include/freetype2` is not `-I<prefix>/include`.
    let text = current.to_string_lossy();
    let have: Vec<&str> = text.split_whitespace().collect();
    if ours.split_whitespace().all(|flag| have.contains(&flag)) {
        return current;
    }
    let mut value = OsString::from(ours);
    value.push(" ");
    value.push(&current);
    value
}

/// `export KEY='value'`, which sh, bash, zsh and fish all accept.
pub fn export_line(key: &str, value: &str) -> String {
    format!("export {}='{}'", key, value.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    type Env = HashMap<&'static str, OsString>;

    fn apply(start: &Env) -> Env {
        dev_env(Path::new("/p"), |k| start.get(k).cloned())
            .unwrap()
            .into_iter()
            .collect()
    }

    fn text(env: &Env, key: &str) -> String {
        env[key].to_str().unwrap().to_string()
    }

    #[test]
    fn keeps_the_callers_values_and_is_idempotent() {
        let sep = if cfg!(windows) { ";" } else { ":" };
        let start = Env::from([
            ("PATH", format!("/usr/bin{sep}/bin").into()),
            ("LDFLAGS", "-Lmine".into()),
        ]);
        let once = apply(&start);
        assert!(text(&once, "PATH").ends_with(&format!("{sep}/usr/bin{sep}/bin")));
        assert!(text(&once, "LDFLAGS").ends_with(" -Lmine"));
        assert!(!once.contains_key("LD_LIBRARY_PATH"));
        // Installed headers win over the system's, matching the linked library.
        assert!(text(&once, "CPPFLAGS").starts_with("-I"));
        assert_eq!(once, apply(&once));
    }

    #[test]
    fn a_longer_path_does_not_count_as_our_flag() {
        let ours = text(&apply(&Env::new()), "CPPFLAGS");
        let start = Env::from([("CPPFLAGS", format!("{ours}/freetype2").into())]);
        assert_eq!(
            text(&apply(&start), "CPPFLAGS"),
            format!("{ours} {ours}/freetype2")
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_path_that_is_not_utf8_is_kept() {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};
        let start = Env::from([("PATH", OsString::from_vec(b"/caf\xe9:/usr/bin".to_vec()))]);
        let path = apply(&start).remove("PATH").unwrap();
        assert!(path.as_bytes().ends_with(b":/caf\xe9:/usr/bin"));
    }

    #[test]
    fn export_line_survives_quotes_and_spaces() {
        assert_eq!(export_line("A", "it's x"), r"export A='it'\''s x'");
    }
}
