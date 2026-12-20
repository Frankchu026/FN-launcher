// SPDX-License-Identifier: GPL-3.0-only
//! Envoltorio sobre Legendary. Los conjuntos de argumentos (install/update/repair/uninstall/launch),
//! el reintento con `--max-shared-memory`, el aislamiento con LEGENDARY_CONFIG_PATH, la lectura de
//! installed.json / assets.json y las expresiones para leer el progreso están portados a Rust a partir
//! de un lanzador de código abierto bajo GPL-3.0.
use crate::config::{self, Config};
use serde_json::Value;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const APP: &str = "Fortnite";

/// Proceso activo junto al id de la operación que lo creó. El id evita que un
/// worker antiguo (tras pausa/cancelación) cierre o espere al proceso nuevo.
static CHILD: Mutex<Option<(u64, Child)>> = Mutex::new(None);
static PAUSED: AtomicBool = AtomicBool::new(false);
static OP_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static STOPPING: Mutex<bool> = Mutex::new(false);
static STOP_DONE: Condvar = Condvar::new();

/// El launcher es GUI: jamás llama a AllocConsole (eso creaba una ventana de
/// consola). Un PowerShell oculto se acopla a la consola de Legendary y le
/// Envía CTRL-BREAK para que guarde los chunks antes de salir.
#[cfg(windows)]
const CTRL_CS: &str = r#"
using System;
using System.Runtime.InteropServices;
public static class FnCtrl {
    [DllImport("kernel32.dll", SetLastError=true)] public static extern bool FreeConsole();
    [DllImport("kernel32.dll", SetLastError=true)] public static extern bool AttachConsole(uint pid);
    [DllImport("kernel32.dll", SetLastError=true)] public static extern bool GenerateConsoleCtrlEvent(uint evt, uint group);
    public static void Send(uint pid) {
        FreeConsole();
        if (AttachConsole(pid)) GenerateConsoleCtrlEvent(1, 0);
        FreeConsole();
    }
}
"#;

#[cfg(windows)]
fn send_ctrl_break(pid: u32) -> bool {
    let cs = std::env::temp_dir().join("fnlauncher-ctrl.cs");
    if fs::write(&cs, CTRL_CS).is_err() {
        return false;
    }
    let script = format!("Add-Type -Path '{}'; [FnCtrl]::Send({});", cs.display(), pid);
    let mut c = Command::new("powershell.exe");
    c.arg("-NoProfile")
        .arg("-NonInteractive")
        .arg("-WindowStyle")
        .arg("Hidden")
        .arg("-Command")
        .arg(script)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    c.spawn().is_ok()
}

#[cfg(not(windows))]
fn send_ctrl_break(_pid: u32) -> bool {
    false
}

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

/// Legendary va incorporado en el ejecutable y se extrae a %APPDATA%\FNLauncher\bin.
// Binario parcheado: `auth`/`status` de Legendary fuerzan una consulta a
// api.legendary.gl que puede fallar (certificado/red) y abortar antes de
// usar el código de Epic. El parche desactiva ese `force=True` para que use
// la versión cacheada; el tamaño del exe es idéntico al original.
static EMBEDDED: &[u8] = include_bytes!("../assets/bin/legendary.exe");

/// Caché de versión incluida en el launcher. Sin este archivo, Legendary
/// consulta api.legendary.gl (certificado self-signed) incluso con `force=False`.
static VERSION_JSON: &str = include_str!("../assets/bin/version.json");

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

/// Crea la configuración y la caché si faltan o están caducadas (>12 h).
fn ensure_cache() {
    let dir = config::legendary_dir();
    let _ = fs::create_dir_all(&dir);
    let cfg = dir.join("config.ini");
    if !cfg.exists() {
        let _ = fs::write(
            &cfg,
            "[Legendary]\ndisable_update_check = true\ndisable_update_notice = true\n",
        );
    }
    let vp = dir.join("version.json");
    let fresh = fs::read_to_string(&vp)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v["last_update"].as_f64())
        .map(|t| now_secs() - t < 12.0 * 3600.0)
        .unwrap_or(false);
    if !fresh {
        if let Ok(mut v) = serde_json::from_str::<Value>(VERSION_JSON) {
            v["last_update"] = serde_json::json!(now_secs());
            if let Ok(s) = serde_json::to_string(&v) {
                let _ = fs::write(&vp, s);
            }
        }
    }
}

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
    ensure_cache();
    let mut c = Command::new(bin());
    c.env("LEGENDARY_CONFIG_PATH", config::legendary_dir());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP: permite avisar solo a
        // este grupo con CTRL_BREAK en vez de matar el árbol a la fuerza.
        c.creation_flags(0x0800_0000 | 0x0000_0200);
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
    // `legendary status --json` consulta api.legendary.gl al arrancar y puede
    // fallar por certificado/proxy aunque la sesión sea válida. user.json es
    // la fuente real de la sesión, así que lo leemos directamente.
    let v = read_json("user.json");
    let name = v["displayName"].as_str().unwrap_or("").trim();
    if name.is_empty() {
        return Ok(None);
    }
    if let Some(exp) = v["refresh_expires_at"].as_str() {
        if !refresh_token_valid(exp) {
            return Ok(None);
        }
    }
    Ok(Some(name.to_string()))
}

/// `refresh_expires_at` viene como `2027-12-19T17:29:10.577Z` (UTC).
fn refresh_token_valid(exp: &str) -> bool {
    let num = |a: usize, b: usize| exp.get(a..b).and_then(|s| s.parse::<i64>().ok());
    let (Some(y), Some(m), Some(d), Some(h), Some(min)) = (
        num(0, 4), num(5, 7), num(8, 10), num(11, 13), num(14, 16),
    ) else {
        return true;
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let (ny, nm, nd) = crate::civil_from_days(now.div_euclid(86400));
    let sod = now.rem_euclid(86400);
    let now_key = (ny, nm as i64, nd as i64, sod / 3600, (sod % 3600) / 60);
    (y, m, d, h, min) > now_key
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
    let err = String::from_utf8_lossy(&out.stderr);
    // Legendary devuelve 0 aunque `auth --code` falle, así que hay que mirar
    // también el log: estos mensajes salen por stderr.
    let network_err = err.contains("CERTIFICATE_VERIFY_FAILED")
        || err.contains("SSLError")
        || err.contains("MaxRetryError")
        || err.contains("ConnectionError");
    let auth_failed = err.contains("Login attempt failed")
        || err.contains("Logging in failed")
        || err.contains("InvalidCredentialsError")
        || err.contains("authorization_code_not_found")
        || err.contains("authorization_code_expired");
    if out.status.success() && !network_err && !auth_failed {
        return Ok(());
    }
    crate::updater::log_line(&format!(
        "login falló: {}",
        err.lines().take(12).collect::<Vec<_>>().join(" | ")
    ));
    if network_err {
        return Err("No se pudo conectar con Epic. Revisa tu conexi\u{f3}n o certificados.".into());
    }
    Err("Código no válido o caducado.".into())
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

/// `legendary list` refresca assets.json y se compara con installed.json.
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

/// install / update / repair, con progreso, log y reintento por MemoryError.
pub fn run_dl(sub: &str, extra: &[String], cfg: &Config, on: impl FnMut(&Progress)) -> Result<(), String> {
    run_dl_app(sub, APP, extra, cfg, on)
}

pub fn run_dl_app(sub: &str, app: &str, extra: &[String], _cfg: &Config, mut on: impl FnMut(&Progress)) -> Result<(), String> {
    let id = OP_ID.fetch_add(1, Ordering::SeqCst) + 1;
    let mut retried = false;
    loop {
        // start_op ya dejó PAUSED=false. Si se pausó/canceló durante un reintento,
        // no lanzar otro proceso (dejaría legendary corriendo en segundo plano).
        if PAUSED.load(Ordering::SeqCst) {
            return Err("cancelled".into());
        }
        let mut args: Vec<String> = vec![sub.into(), app.into(), "-y".into(), "--skip-sdl".into()];
        args.extend(extra.iter().cloned());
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
        *CHILD.lock().unwrap() = Some((id, child));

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

        let mine = match CHILD.lock().unwrap().take() {
            Some((child_id, c)) if child_id == id => Some(c),
            _ => None,
        };
        match mine {
            None => return Err("cancelled".into()),
            Some(mut c) => {
                if matches!(c.wait(), Ok(s) if s.success()) { return Ok(()); }
                if mem && !retried { retried = true; continue; }
                return Err(if last_err.is_empty() { "La operación falló. Revisa los registros.".into() } else { last_err });
            }
        }
    }
}

/// DLCs de Fortnite que se pueden instalar por separado.
pub const DLC_LEGO: &str = "d8f7763e07d74c209d760a679f9ed6ac";
pub const DLC_OG: &str = "6c914d2868bc4595a470c0edf7544c84";

/// Archivos opcionales de alta calidad junto con los componentes básicos.
/// Componentes basicos (calidad baja), sin recursos opcionales de alta resolucion.
const BASE_TAGS: &[&str] = &[
    "",
    "CosmeticPreInstall",
    "DefaultGameplayChunk",
    "Encrypted",
    "FatCosmo",
    "FNOne",
    "FortniteBR",
    "FortniteBREpicOnDemand",
    "FortniteBRHighOnDemand",
    "FortniteBRHighOptionalInstall",
    "FortniteBRHighOptionalInstallPlaceholder",
    "FortniteBROnDemand",
    "FortniteBRSharedIAD_DisableSharedIAD",
    "FortniteBRSharedIAD_EnableSharedIAD",
    "FortniteCatchAll",
    "FrontEnd",
    "GFP_BaseInstallRoot",
    "GFP_BlitzRoot",
    "GFP_BlitzRootSharedIAD_DisableSharedIAD",
    "GFP_BlitzRootSharedIAD_EnableSharedIAD",
    "GFP_BRCosmetics",
    "GFP_BRCosmeticsInstallOnDemand",
    "GFP_BRCosmeticsInstallOnDemandFat",
    "GFP_BRRoot",
    "GFP_CreativeRoot",
    "GFP_CreativeRootCreativeIAD_DisableCreativeIAD",
    "GFP_CreativeRootCreativeIAD_EnableCreativeIAD",
    "GFP_JunoRoot",
    "GFP_SaveTheWorldRoot",
    "GFP_Sparks",
    "Globals",
    "Langde",
    "Langes419",
    "LangesES",
    "Langfr",
    "Langit",
    "Langpl",
    "Langru",
    "LangzhCN",
    "Startup",
    "UnusedOldEarlyStartupPatcherChunk",
];

/// Recursos opcionales (texturas y demas archivos de alta calidad).
const HIGH_QUALITY_TAGS: &[&str] = &[
    "CosmeticPreInstallOptional",
    "DefaultGameplayChunkOptional",
    "EncryptedOptional",
    "FatCosmoOptional",
    "FNOneOptional",
    "FortniteBROnDemandOptional",
    "FortniteBROptional",
    "FortniteCatchAllOptional",
    "FrontEndOptional",
    "GFP_BaseInstallRootOptional",
    "GFP_BlitzRootOptional",
    "GFP_BRCosmeticsOptional",
    "GFP_BRRootOptional",
    "GFP_CreativeRootOptional",
    "GFP_JunoRootOptional",
    "GFP_SaveTheWorldRootOptional",
    "GFP_SparksOptional",
    "LangdeOptional",
    "Langes419Optional",
    "LangesESOptional",
    "LangfrOptional",
    "LangitOptional",
    "LangplOptional",
    "LangruOptional",
    "LangzhCNOptional",
    "StartupOptional",
];

pub fn install_args(dir: &str, high_quality: bool, all_dlcs: bool) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "--platform".into(),
        "Windows".into(),
        "--base-path".into(),
        dir.into(),
    ];
    if all_dlcs {
        args.push("--with-dlcs".into());
    } else {
        args.push("--skip-dlcs".into());
    }
    let tags: Vec<&str> = if high_quality {
        BASE_TAGS.iter().chain(HIGH_QUALITY_TAGS.iter()).copied().collect()
    } else {
        BASE_TAGS.to_vec()
    };
    for tag in tags {
        args.push("--install-tag".into());
        args.push(tag.into());
    }
    args
}

pub fn dlc_args(dir: &str) -> Vec<String> {
    vec![
        "--platform".into(),
        "Windows".into(),
        "--base-path".into(),
        dir.into(),
        "--skip-dlcs".into(),
    ]
}

pub fn uninstall() -> Result<(), String> {
    let out = cmd().args(["uninstall", APP, "-y"]).stdin(Stdio::null()).output().map_err(spawn_err)?;
    if out.status.success() { Ok(()) } else { Err("No se pudo desinstalar.".into()) }
}

/// Mata el proceso y todo su árbol. Legendary es un ejecutable de Python y
/// lanza workers "--multiprocessing-fork"; Child::kill() solo mata el padre
/// y deja los hijos descargando en segundo plano.
fn kill_tree(pid: u32) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut t = Command::new("taskkill");
        t.args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        t.creation_flags(0x0800_0000); // CREATE_NO_WINDOW (launcher es GUI)
        let _ = t.status();
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
    }
}

/// Pausar (pause = true) o cancelar la descarga en curso. No bloquea la UI:
/// la espera a que Legendary guarde el estado se hace en segundo plano.
pub fn stop(pause: bool) {
    PAUSED.store(pause, Ordering::SeqCst);
    let mut stopping = STOPPING.lock().unwrap();
    if *stopping {
        return; // ya se está deteniendo el proceso anterior
    }
    *stopping = true;
    drop(stopping);

    std::thread::spawn(move || {
        if let Some((_id, mut c)) = CHILD.lock().unwrap().take() {
            let pid = c.id();
            let graceful = send_ctrl_break(pid);
            // CTRL_BREAK hace que Legendary guarde los chunks ya descargados;
            // un kill directo los pierde y la siguiente ejecución empieza de cero.
            let mut exited = false;
            if graceful {
                for _ in 0..80 {
                    if c.try_wait().ok().flatten().is_some() {
                        exited = true;
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
            if !exited {
                kill_tree(pid);
                let _ = c.kill();
            }
            let _ = c.wait();
        }
        let mut stopping = STOPPING.lock().unwrap();
        *stopping = false;
        STOP_DONE.notify_all();
    });
}

/// Espera (en el hilo de la operación, nunca en la UI) a que acabe una
/// detención en curso antes de lanzar otra, para no solapar dos Legendary.
pub fn wait_stop() {
    let mut stopping = STOPPING.lock().unwrap();
    while *stopping {
        stopping = STOP_DONE.wait(stopping).unwrap();
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caducidad_token_refresco() {
        assert!(refresh_token_valid("2099-12-31T23:59:59.000Z"));
        assert!(!refresh_token_valid("2000-01-01T00:00:00.000Z"));
        assert!(refresh_token_valid("formato-desconocido"));
    }
}
