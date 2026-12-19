// SPDX-License-Identifier: GPL-3.0-only
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Config {
    pub install_dir: String,
    pub language: String,
    /// 0 = automático (--max-workers)
    pub max_workers: u32,
    /// --no-https (descarga sin HTTPS)
    pub no_https: bool,
    pub skip_version_check: bool,
    pub launch_args: String,
    /// Comprobar nuevas versiones del launcher (la instalación siempre se confirma).
    pub auto_update: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            install_dir: "C:\\Games\\FN".into(),
            language: "es".into(),
            max_workers: 0,
            no_https: false,
            skip_version_check: false,
            launch_args: String::new(),
            auto_update: true,
        }
    }
}

pub fn app_dir() -> PathBuf {
    let mut p = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
    p.push("FNLauncher");
    let _ = std::fs::create_dir_all(&p);
    p
}

/// Configuración de Legendary aislada de la del usuario mediante LEGENDARY_CONFIG_PATH.
pub fn legendary_dir() -> PathBuf {
    let p = app_dir().join("legendary");
    let _ = std::fs::create_dir_all(&p);
    p
}

pub fn logs_dir() -> PathBuf {
    let p = app_dir().join("logs");
    let _ = std::fs::create_dir_all(&p);
    p
}

fn file() -> PathBuf {
    app_dir().join("config.json")
}

pub fn load() -> Config {
    std::fs::read_to_string(file())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save(c: &Config) {
    if let Ok(s) = serde_json::to_string_pretty(c) {
        let _ = std::fs::write(file(), s);
    }
}
