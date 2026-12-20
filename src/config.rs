// SPDX-License-Identifier: GPL-3.0-only
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

const LEGACY_DEFAULT: &str = "C:\\Games\\FN";

/// Morado original de la barra de descarga (se usa si el config no tiene el campo).
pub fn default_progress_color() -> [u8; 3] {
    [110, 100, 255]
}

/// Documentos\FN del usuario actual.
pub fn default_install_dir() -> String {
    let docs = dirs::document_dir()
        .unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join("Documents"));
    docs.join("FN").to_string_lossy().into_owned()
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Config {
    pub install_dir: String,
    pub language: String,
    pub skip_version_check: bool,
    pub launch_args: String,
    /// Comprobar nuevas versiones del launcher (la instalación siempre se confirma).
    pub auto_update: bool,
    /// Animación de nieve (solo disponible en temporada navideña).
    pub snow: bool,
    /// Color RGB de la barra de progreso de descargas.
    #[serde(default = "default_progress_color")]
    pub progress_color: [u8; 3],
}

impl Default for Config {
    fn default() -> Self {
        Self {
            install_dir: default_install_dir(),
            language: "es".into(),
            skip_version_check: false,
            launch_args: String::new(),
            auto_update: true,
            snow: false,
            progress_color: default_progress_color(),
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
    let mut cfg: Config = std::fs::read_to_string(file())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    // Si el perfil guardó el valor anterior (o está vacío), usar el nuevo
    // directorio por defecto sin sobrescribir una carpeta elegida a mano.
    if cfg.install_dir.trim().is_empty() || cfg.install_dir == LEGACY_DEFAULT {
        cfg.install_dir = default_install_dir();
    }
    cfg
}

pub fn save(c: &Config) {
    if let Ok(s) = serde_json::to_string_pretty(c) {
        let _ = std::fs::write(file(), s);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ruta_por_defecto_termina_en_fn() {
        let p = default_install_dir();
        assert!(!p.is_empty());
        assert!(p.ends_with("FN"), "{p}");
    }

    #[test]
    fn color_de_la_barra_por_defecto_es_morado() {
        assert_eq!(Config::default().progress_color, [110, 100, 255]);
        // Un config.json antiguo, sin el campo, debe seguir usando el morado.
        let c: Config = serde_json::from_str(r#"{"language":"es"}"#).unwrap();
        assert_eq!(c.progress_color, [110, 100, 255]);
    }
}
