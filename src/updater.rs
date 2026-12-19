// SPDX-License-Identifier: GPL-3.0-only
//! Auto-actualización del launcher desde el último release de GitHub.
//! No añade dependencias: PowerShell hace de cliente HTTP y calcula el SHA256.

use crate::config;
use serde::Deserialize;
use std::io::Write;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

const API_LATEST: &str = "https://api.github.com/repos/Frankchu026/FN-launcher/releases/latest";
const SETUP_NAME: &str = "FN-Launcher-Setup.exe";
const HASH_NAME: &str = "FN-Launcher-Setup.exe.sha256";
const PS_TLS: &str = "[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12; ";

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Debug)]
pub struct LauncherUpdate {
    pub version: String,
    pub notes: String,
    pub setup_url: String,
    pub hash: String,
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
}

/// Devuelve Some si el último release publicado es más nuevo que este binario.
pub fn check_latest() -> Result<Option<LauncherUpdate>, String> {
    // Sin releases publicados GitHub responde 404: no es un error de red.
    let json = match http_text(API_LATEST) {
        Ok(j) => j,
        Err(e) if e.contains("404") || e.contains("Not Found") => {
            log_line("Todavía no hay releases publicados.");
            return Ok(None);
        }
        Err(e) => return Err(e),
    };
    let json = json.trim_start_matches('\u{feff}');
    let release: GhRelease =
        serde_json::from_str(json).map_err(|e| format!("JSON de GitHub no válido: {e}"))?;

    let version = normalize_version(&release.tag_name);
    if !is_newer(&version, CURRENT_VERSION) {
        return Ok(None);
    }

    // El workflow adjunta los archivos después de publicar la release: si aún
    // no están, no es un error; se volverá a intentar en la siguiente campana.
    let Some(setup) = release
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case(SETUP_NAME))
    else {
        log_line("La release no tiene todavía el instalador.");
        return Ok(None);
    };
    let Some(hash_asset) = release
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case(HASH_NAME))
    else {
        log_line("La release no tiene todavía el hash SHA256.");
        return Ok(None);
    };

    let hash_raw = http_text(&hash_asset.browser_download_url)?;
    let hash = hash_raw
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("El hash SHA256 publicado no es válido.".into());
    }

    log_line(&format!(
        "Release {version} disponible (instalada {CURRENT_VERSION})"
    ));
    Ok(Some(LauncherUpdate {
        version,
        notes: release.body.trim().chars().take(400).collect(),
        setup_url: setup.browser_download_url.clone(),
        hash,
    }))
}

/// Descarga, verifica y lanza el instalador en silencio.
/// El instalador cierra esta app y la reabre al terminar (/RESTARTAPPLICATIONS).
pub fn install(update: &LauncherUpdate) -> Result<(), String> {
    let dir = config::app_dir().join("updates");
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("No se pudo crear {}: {e}", dir.display()))?;
    let setup = dir.join(SETUP_NAME);

    let url = ps_str(&update.setup_url);
    let out = ps_str(&setup.to_string_lossy());
    let script = format!(
        "Invoke-WebRequest -Uri {url} -OutFile {out} -UseBasicParsing -TimeoutSec 600; if (-not (Test-Path -LiteralPath {out})) {{ throw 'No se descargó el instalador' }}"
    );
    powershell(&script)?;
    log_line(&format!("Instalador descargado: {}", setup.display()));

    let hash_script = format!("(Get-FileHash -Algorithm SHA256 -LiteralPath {out}).Hash.ToLowerInvariant()");
    let actual = powershell(&hash_script)?;
    if actual.trim() != update.hash {
        let _ = std::fs::remove_file(&setup);
        return Err("La descarga no coincide con el SHA256 publicado; no se instaló nada.".into());
    }
    log_line(&format!("SHA256 verificado: {}", update.hash));

    let mut cmd = Command::new(&setup);
    cmd.args([
        "/VERYSILENT",
        "/NORESTART",
        "/CLOSEAPPLICATIONS",
        "/RESTARTAPPLICATIONS",
    ]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd.spawn()
        .map_err(|e| format!("No se pudo iniciar el instalador: {e}"))?;
    log_line("Instalador iniciado");
    Ok(())
}

fn http_text(url: &str) -> Result<String, String> {
    let u = ps_str(url);
    let script = format!(
        "$r = Invoke-WebRequest -Uri {u} -UseBasicParsing -TimeoutSec 30 -Headers @{{'User-Agent'='FN-Launcher/{v}';'Accept'='application/vnd.github+json';'Cache-Control'='no-cache'}}; $r.Content",
        v = CURRENT_VERSION
    );
    let body = powershell(&script)?;
    if body.trim().is_empty() {
        return Err("GitHub devolvió una respuesta vacía.".into());
    }
    Ok(body)
}

fn powershell(script: &str) -> Result<String, String> {
    let full = format!("{PS_TLS}{script}");
    let mut cmd = Command::new("powershell.exe");
    cmd.args(["-NoProfile", "-NonInteractive", "-NoLogo", "-Command", &full]);
    cmd.stdin(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let out = cmd
        .output()
        .map_err(|e| format!("No se pudo ejecutar PowerShell: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let line = err
            .lines()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("PowerShell falló.");
        return Err(line.trim().to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

fn ps_str(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

fn normalize_version(tag: &str) -> String {
    let t = tag.trim().trim_start_matches(|c| c == 'v' || c == 'V');
    t.split(['-', '+']).next().unwrap_or(t).to_string()
}

fn parse_version(s: &str) -> Option<(u64, u64, u64)> {
    let mut it = s.trim().split('.');
    let a = it.next()?.parse().ok()?;
    let b = it.next().unwrap_or("0").parse().ok()?;
    let c = it.next().unwrap_or("0").parse().ok()?;
    Some((a, b, c))
}

fn is_newer(remote: &str, local: &str) -> bool {
    match (parse_version(remote), parse_version(local)) {
        (Some(r), Some(l)) => r > l,
        _ => false,
    }
}

/// Escribe un evento en %APPDATA%\FNLauncher\logs\updater.log.
pub fn log_line(line: &str) {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let path = config::logs_dir().join("updater.log");
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(f, "{secs} {line}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compara_versiones() {
        // La versión depende del Cargo.toml vigente; comprobamos con valores
        // calculados a partir de ella para que el test no se rompa al hacer bump.
        assert!(is_newer("999.0.0", CURRENT_VERSION));
        assert!(!is_newer(CURRENT_VERSION, CURRENT_VERSION));
        assert!(!is_newer("0.0.1", CURRENT_VERSION));
    }

    #[test]
    fn normaliza_tags() {
        assert_eq!(normalize_version("v1.2.3-beta.1"), "1.2.3");
        assert_eq!(normalize_version("V10.0"), "10.0");
    }

    #[test]
    fn parsea_versiones() {
        assert_eq!(parse_version("1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse_version("1.2"), Some((1, 2, 0)));
        assert_eq!(parse_version("x"), None);
    }
}