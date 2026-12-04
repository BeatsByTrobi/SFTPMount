//! Server profiles, persisted as JSON in the per-user config directory.
//! Secrets (passwords / key passphrases) never touch this file: they live in
//! the OS credential store (see `secrets.rs`).

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum AuthKind {
    #[default]
    Password,
    KeyFile,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerProfile {
    pub id: u64,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub auth: AuthKind,
    /// Private key path (OpenSSH or PuTTY .ppk) when `auth == KeyFile`.
    pub key_path: String,
    /// Remote directory that becomes the drive root. Empty = login home dir.
    pub remote_path: String,
    /// Drive letter, e.g. 'S'. `None` = first free letter from Z downwards.
    pub drive_letter: Option<char>,
    pub read_only: bool,
    /// Present the drive as a network drive, so Windows treats it as slow remote
    /// storage (e.g. scheduled Defender scans skip network drives by default).
    pub network_drive: bool,
    pub auto_mount: bool,
    /// Trust-on-first-use SHA256 host key fingerprint.
    pub host_fingerprint: Option<String>,
}

impl Default for ServerProfile {
    fn default() -> Self {
        Self {
            id: 0,
            name: String::new(),
            host: String::new(),
            port: 22,
            username: String::new(),
            auth: AuthKind::Password,
            key_path: String::new(),
            remote_path: String::new(),
            drive_letter: None,
            read_only: false,
            network_drive: true,
            auto_mount: false,
            host_fingerprint: None,
        }
    }
}

impl ServerProfile {
    pub fn display_name(&self) -> String {
        if !self.name.trim().is_empty() {
            self.name.clone()
        } else if !self.host.is_empty() {
            format!("{}@{}", self.username, self.host)
        } else {
            "New server".to_string()
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Config {
    pub servers: Vec<ServerProfile>,
    /// Seconds remote metadata is cached for. Higher = fewer round trips.
    pub cache_ttl_secs: u64,
}

impl Config {
    pub fn next_id(&self) -> u64 {
        self.servers.iter().map(|s| s.id).max().unwrap_or(0) + 1
    }

    pub fn load() -> Self {
        let path = config_file();
        let mut cfg: Config = std::fs::read(&path)
            .ok()
            .and_then(|bytes| match serde_json::from_slice(&bytes) {
                Ok(cfg) => Some(cfg),
                Err(e) => {
                    log::error!("config {} unreadable: {e}", path.display());
                    None
                }
            })
            .unwrap_or_default();
        if cfg.cache_ttl_secs == 0 {
            cfg.cache_ttl_secs = 10;
        }
        cfg
    }

    pub fn save(&self) -> std::io::Result<()> {
        let path = config_file();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let json = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        // Write to a temp file and rename for an atomic replace.
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, &path)
    }
}

pub fn app_dir() -> PathBuf {
    #[cfg(windows)]
    let base = std::env::var_os("APPDATA").map(PathBuf::from);
    #[cfg(not(windows))]
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")));
    base.unwrap_or_else(|| PathBuf::from("."))
        .join("DiskMountSFTP")
}

fn config_file() -> PathBuf {
    app_dir().join("servers.json")
}
