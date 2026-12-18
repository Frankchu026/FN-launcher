// SPDX-License-Identifier: GPL-3.0-only
//! Envoltorio sobre Legendary. Los conjuntos de argumentos (install/update/repair/uninstall/launch),
//! el reintento con `--max-shared-memory`, el aislamiento con LEGENDARY_CONFIG_PATH, la lectura de
//! installed.json / assets.json y las expresiones para leer el progreso están portados a Rust a partir
//! de Heroic Games Launcher (https://github.com/Heroic-Games-Launcher/HeroicGamesLauncher, GPL-3.0).
use crate::config::{self, Config};
use serde_json::Value;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

pub const APP: &str = "Fortnite";

static CHILD: Mutex<Option<Child>> = Mutex::new(None);
static PAUSED: AtomicBool = AtomicBool::new(false);

#[derive(Default, Clone)]
pub struct Progress {
    pub pct: f32,
    pub eta: String,
    pub downloaded: f32,
    pub down: f32,
    pub disk: f32,
}

pub struct Installed {
    pub version: String,
    pub path: String,
}

pub fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

fn exe_name() -> &'static str {
    if cfg!(windows) { "legendary.exe" } else { "legendary" }
}

fn managed_bin() -> PathBuf {
    config::app_dir().join("bin").join(exe_name())
}

/// Legendary (fork de Heroic) va incorporado en el ejecutable y se extrae a %APPDATA%\FNLauncher\bin.
static EMBEDDED: &[u8] = include_bytes!("../assets/bin/legendary.exe");

pub fn ensure_binary() -> Result<(), String> {
    let dest = managed_bin();
    if fs::metadata(&dest).map(|m| m.len()).ok() == Some(EMBEDDED.len() as u64) {
        return Ok(());
    }
    fs::create_dir_all(dest.parent().unwrap()).map_err(|e| e.to_string())?;
    let tmp = dest.with_extension("part");
    fs::write(&tmp, EMBEDDED).map_err(|e| format!("No se pudo preparar Legendary: {e}"))?;
    fs::rename(&tmp, &dest).map_err(|e| format!("No se pudo preparar Legendary: {e}"))
}

fn bin() -> PathBuf {
    managed_bin()
}

fn cmd() -> Command {
    let mut c = Command::new(bin());
    c.env("LEGENDARY_CONFIG_PATH", config::legendary_dir());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    c
}

fn spawn_err(e: std::io::Error) -> String {
    if e.kind() == std::io::ErrorKind::NotFound {
        "No se encuentra Legendary.".into()
    } else {
        e.to_string()
    }
}

pub fn account() -> Result<Option<String>, String> {
    let out = cmd().args(["status", "--json"]).stdin(Stdio::null()).output().map_err(spawn_err)?;
    let v: Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
    let name = v["account"].as_str().unwrap_or("");
    if name.is_empty() || name.contains("not logged in") { Ok(None) } else { Ok(Some(name.to_string())) }
}

/// Acepta el código suelto, o el JSON de Epic con `authorizationCode`.
pub fn login(input: &str) -> Result<(), String> {
    let t = input.trim();
    let code = serde_json::from_str::<Value>(t)
        .ok()
        .and_then(|v| v["authorizationCode"].as_str().map(String::from))
        .unwrap_or_else(|| t.trim_matches('"').to_string());
    if code.is_empty() || code == "null" { return Err("Código no válido.".into()); }
    let out = cmd().args(["auth", "--code", &code]).stdin(Stdio::null()).output().map_err(spawn_err)?;
    if out.status.success() { Ok(()) } else { Err("Código no válido o caducado.".into()) }
}

pub fn logout() {
    let _ = cmd().args(["auth", "--delete"]).stdin(Stdio::null()).output();
}

fn read_json(name: &str) -> Value {
    fs::read_to_string(config::legendary_dir().join(name))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Value::Null)
}

pub fn installed() -> Option<Installed> {
    let v = read_json("installed.json");
    let g = v.get(APP)?;
    Some(Installed {
        version: g["version"].as_str()?.to_string(),
        path: g["install_path"].as_str().unwrap_or("").to_string(),
    })
}

/// Como Heroic: `legendary list` refresca assets.json y se compara con installed.json.
pub fn update_available() -> bool {
    let Some(inst) = installed() else { return false };
    let _ = cmd().arg("list").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
    let assets = read_json("assets.json");
    let latest = assets
        .get("Windows")
        .and_then(|a| a.as_array())
        .and_then(|a| a.iter().find(|x| x["app_name"] == APP))
        .and_then(|x| x["build_version"].as_str());
    matches!(latest, Some(l) if l != inst.version)
}

fn num_after(line: &str, key: &str) -> Option<f32> {
    let i = line.find(key)?;
    line[i + key.len()..]
        .split_whitespace()
        .next()?
        .trim_end_matches(|c| c == ',' || c == '%')
        .parse()
        .ok()
}

fn log_file(name: &str) -> Option<File> {
    OpenOptions::new().create(true).append(true).open(config::logs_dir().join(format!("{name}.log"))).ok()
}

/// install / update / repair, con progreso, log y reintento por MemoryError (igual que Heroic).
pub fn run_dl(sub: &str, extra: &[String], cfg: &Config, mut on: impl FnMut(&Progress)) -> Result<(), String> {
    PAUSED.store(false, Ordering::SeqCst);
    let mut retried = false;
    loop {
        let mut args: Vec<String> = vec![sub.into(), APP.into(), "-y".into(), "--skip-sdl".into()];
        args.extend(extra.iter().cloned());
        if cfg.max_workers > 0 {
            args.push("--max-workers".into());
            args.push(cfg.max_workers.to_string());
        }
        if cfg.no_https { args.push("--no-https".into()); }
        if retried {
            args.push("--max-shared-memory".into());
            args.push("5000".into());
        }

        let mut child = cmd()
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(spawn_err)?;
        let stderr = child.stderr.take().ok_or("Sin salida de Legendary")?;
        *CHILD.lock().unwrap() = Some(child);

        let mut log = log_file(sub);
        let mut p = Progress::default();
        let (mut mem, mut last_err) = (false, String::new());
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if let Some(f) = log.as_mut() { let _ = writeln!(f, "{line}"); }
            if line.contains("MemoryError") { mem = true; }
            if line.contains("ERROR") || line.contains("CRITICAL") { last_err = line.clone(); }
            if let Some(v) = num_after(&line, "Downloaded: ") { p.downloaded = v; }
            if let Some(v) = num_after(&line, "Download\t- ") { p.down = v; }
            if let Some(v) = num_after(&line, "Disk\t- ") { p.disk = v; }
            if let Some(i) = line.find("ETA: ") {
                p.eta = line[i + 5..].split_whitespace().next().unwrap_or("").to_string();
            }
            if let Some(v) = num_after(&line, "Progress: ") {
                p.pct = v;
                on(&p);
            }
        }

        match CHILD.lock().unwrap().take() {
            None => return Err("cancelled".into()),
            Some(mut c) => {
                if matches!(c.wait(), Ok(s) if s.success()) { return Ok(()); }
                if mem && !retried { retried = true; continue; }
                return Err(if last_err.is_empty() { "La operación falló. Revisa los registros.".into() } else { last_err });
            }
        }
    }
}

pub fn install_args(dir: &str) -> Vec<String> {
    ["--platform", "Windows", "--base-path", dir, "--skip-dlcs"].iter().map(|s| s.to_string()).collect()
}

pub fn uninstall() -> Result<(), String> {
    let out = cmd().args(["uninstall", APP, "-y"]).stdin(Stdio::null()).output().map_err(spawn_err)?;
    if out.status.success() { Ok(()) } else { Err("No se pudo desinstalar.".into()) }
}

/// Pausar (pause = true) o cancelar la descarga en curso. Legendary retoma donde se quedó.
pub fn stop(pause: bool) {
    PAUSED.store(pause, Ordering::SeqCst);
    if let Some(mut c) = CHILD.lock().unwrap().take() {
        let _ = c.kill();
        let _ = c.wait();
    }
}

pub fn was_paused() -> bool {
    PAUSED.swap(false, Ordering::SeqCst)
}

pub fn launch(cfg: &Config) -> Result<Child, String> {
    let mut c = cmd();
    c.args(["launch", APP]);
    if cfg.skip_version_check { c.arg("--skip-version-check"); }
    if !cfg.language.is_empty() { c.args(["--language", &cfg.language]); }
    for a in cfg.launch_args.split_whitespace() { c.arg(a); }
    let err = log_file("launch").map(Stdio::from).unwrap_or_else(Stdio::null);
    c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(err).spawn().map_err(spawn_err)
}
