//! Configuration: `~/.config/anamnesis/config.toml`, every path overridable so the
//! app can run against a local fixture.

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Address to listen on. Deliberately not a well-known port.
    #[serde(default = "default_listen")]
    pub listen: String,
    #[serde(default = "default_nas_root")]
    pub nas_root: PathBuf,
    #[serde(default = "default_snapshot_dir")]
    pub snapshot_dir: PathBuf,
    #[serde(default = "default_recycle_dir")]
    pub recycle_dir: PathBuf,
    #[serde(default = "default_journal_identifier")]
    pub journal_identifier: String,
    /// The share's path as it appears in the delete log (Samba's view of nas_root).
    #[serde(default = "default_share_path")]
    pub share_path: String,
    /// Days the recycle bin keeps items (recycle-clean.timer), for "days left".
    /// Zone of the times in snapshot names: "utc" (sanoid on zues) or "local".
    #[serde(default)]
    pub snapshot_name_zone: crate::snapshots::NameZone,
    #[serde(default = "default_recycle_days")]
    pub recycle_days: u32,
    /// Replaces the `journalctl` invocation (argv form); tests feed canned JSON this way.
    #[serde(default)]
    pub journal_cmd: Option<Vec<String>>,
    /// Where the restore log lives. Default: `~/.local/state/anamnesis`.
    #[serde(default)]
    pub state_dir: Option<PathBuf>,
    /// Basic-auth username; also what the restore log records as "who".
    #[serde(default = "default_username")]
    pub username: String,
    /// argon2 PHC string from `anamnesis hash-password`. Required to serve.
    #[serde(default)]
    pub password_hash: Option<String>,
}

fn default_listen() -> String {
    "0.0.0.0:8585".into()
}
fn default_nas_root() -> PathBuf {
    "/NAS".into()
}
fn default_snapshot_dir() -> PathBuf {
    "/NAS/.zfs/snapshot".into()
}
fn default_recycle_dir() -> PathBuf {
    "/NAS/.recycle".into()
}
fn default_journal_identifier() -> String {
    "smbd_audit".into()
}
fn default_share_path() -> String {
    "/NAS".into()
}
fn default_recycle_days() -> u32 {
    30
}
fn default_username() -> String {
    "pthompson13".into()
}

fn home() -> Result<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .context("HOME is not set")
}

pub fn default_config_path() -> Result<PathBuf> {
    Ok(home()?.join(".config/anamnesis/config.toml"))
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading config {}", path.display()))?;
        let mut cfg: Config =
            toml::from_str(&text).with_context(|| format!("parsing config {}", path.display()))?;
        // Relative paths in the config are relative to the config file, so a
        // fixture config works from any working directory.
        let base = path.parent().unwrap_or(Path::new("."));
        for p in [&mut cfg.nas_root, &mut cfg.snapshot_dir, &mut cfg.recycle_dir] {
            if p.is_relative() {
                *p = base.join(&*p);
            }
        }
        if let Some(sd) = &mut cfg.state_dir
            && sd.is_relative()
        {
            *sd = base.join(&*sd);
        }
        if cfg.username.is_empty() || cfg.username.contains(':') {
            bail!("username must be non-empty and contain no ':'");
        }
        Ok(cfg)
    }

    /// `state_dir` from the config, else `$ANAMNESIS_STATE_DIR` (set by the
    /// packaged systemd unit), else `~/.local/state/anamnesis`.
    pub fn state_dir(&self) -> Result<PathBuf> {
        if let Some(p) = &self.state_dir {
            return Ok(p.clone());
        }
        if let Some(p) = std::env::var_os("ANAMNESIS_STATE_DIR").filter(|p| !p.is_empty()) {
            return Ok(PathBuf::from(p));
        }
        Ok(home()?.join(".local/state/anamnesis"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_apply() {
        let cfg: Config = toml::from_str("").unwrap();
        assert_eq!(cfg.listen, "0.0.0.0:8585");
        assert_eq!(cfg.snapshot_dir, PathBuf::from("/NAS/.zfs/snapshot"));
        assert!(cfg.password_hash.is_none());
    }

    #[test]
    fn unknown_keys_rejected() {
        assert!(toml::from_str::<Config>("lisen = \"x\"").is_err());
    }
}
