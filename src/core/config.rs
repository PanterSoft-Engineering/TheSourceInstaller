use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Config {
    pub strict_isolation: bool,
    pub log_level: String,
    /// Directory of the shared build cache; none by default.
    pub cache_dir: Option<PathBuf>,
}

#[derive(Debug, Deserialize)]
struct ConfigFile {
    strict_isolation: Option<bool>,
    log_level: Option<String>,
    cache_dir: Option<PathBuf>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            strict_isolation: true,
            log_level: "info".to_string(),
            cache_dir: None,
        }
    }
}

impl Config {
    /// The cache directory: `TSI_CACHE_DIR`, else `cache_dir` in tsi.toml. An empty
    /// variable turns the cache off for one command.
    pub fn cache_dir(&self) -> Option<PathBuf> {
        match std::env::var_os("TSI_CACHE_DIR") {
            Some(dir) if dir.is_empty() => None,
            Some(dir) => Some(dir.into()),
            None => self.cache_dir.clone(),
        }
    }

    pub fn load(prefix: &Path) -> Self {
        let path = prefix.join("tsi.toml");
        if !path.exists() {
            return Self::default();
        }
        let toml = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) => {
                log::warn!("Failed to read config {}: {}", path.display(), e);
                return Self::default();
            }
        };
        let cfg = match toml::from_str::<ConfigFile>(&toml) {
            Ok(c) => c,
            Err(e) => {
                log::warn!("Failed to parse config {}: {}", path.display(), e);
                return Self::default();
            }
        };
        Self {
            strict_isolation: cfg.strict_isolation.unwrap_or(true),
            log_level: cfg.log_level.unwrap_or_else(|| "info".to_string()),
            cache_dir: cfg.cache_dir,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unparseable_config_keeps_the_safe_default() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("tsi.toml"), "strict_isolation = [oops").unwrap();
        let cfg = Config::load(tmp.path());
        assert!(cfg.strict_isolation);
        assert_eq!(cfg.log_level, "info");
        assert!(Config::default().strict_isolation);
    }
}
