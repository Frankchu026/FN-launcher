// SPDX-License-Identifier: GPL-3.0-only
// Sin consola nunca, ni en debug: todo lo que hace Legendary queda en %APPDATA%\FNLauncher\logs
#![cfg_attr(windows, windows_subsystem = "windows")]

mod config;
mod legendary;
mod updater;

use eframe::egui;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Color de fondo del icono de la app (morado/rosa del degradado).
const ICON_BG: egui::Color32 = egui::Color32::from_rgb(208, 111, 204);

#[derive(Clone, Copy)]
struct Snowflake {
    x: f32,
    y: f32,
    speed: f32,
    radius: f32,
    phase: f32,
    alpha: u8,
}

fn new_snowflakes() -> Vec<Snowflake> {
    let mut seed = 0x1234_5678u64;
    let mut next = || {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (seed >> 32) as f32 / u32::MAX as f32
    };
    let mut flakes = Vec::with_capacity(90);
    for _ in 0..90 {
        flakes.push(Snowflake {
            x: next(),
            y: next(),
            speed: 0.025 + next() * 0.045,
            radius: 1.0 + next() * 2.2,
            phase: next() * std::f32::consts::TAU,
            alpha: 110 + (next() * 110.0) as u8,
        });
    }
    flakes
}

/// Días desde el epoch a (año, mes, día), algoritmo civil de Hinnant.
pub(crate) fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u32;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let doy = doy as i64;
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (mp + if mp < 10 { 3 } else { -9 }) as u32;
    (y + if m <= 2 { 1 } else { 0 }, m, d)
}

/// Hora de España (CET, UTC+1) para estas fechas de invierno.
fn madrid_now() -> (u32, u32, u32, u32) {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
        + 3600;
    let days = secs.div_euclid(86400);
    let sod = secs.rem_euclid(86400);
    let (_, month, day) = civil_from_days(days);
    (month, day, (sod / 3600) as u32, ((sod % 3600) / 60) as u32)
}

/// Del 19 dic 18:15 al 6 ene 20:00, hora de España.
fn snow_season_active_at(month: u32, day: u32, minutes: u32) -> bool {
    match (month, day) {
        (12, 19) => minutes >= 18 * 60 + 15,
        (12, 20..=31) => true,
        (1, 1..=5) => true,
        (1, 6) => minutes < 20 * 60,
        _ => false,
    }
}

fn snow_season_active() -> bool {
    let (month, day, hour, minute) = madrid_now();
    snow_season_active_at(month, day, hour * 60 + minute)
}

fn main() -> eframe::Result<()> {
    // Modo login: abre SOLO la ventana WebView2 de Epic para iniciar sesión y sale.
    // Se ejecuta como proceso separado para que WebView2 no se use en la UI principal.
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--login") {
        run_login_mode();
        return Ok(());
    }

    let viewport = egui::ViewportBuilder::default()
        .with_title("FN Launcher")
        .with_inner_size([1280.0, 720.0])
        .with_min_inner_size([900.0, 560.0]);

    let viewport = if let Some(icon) = load_app_icon() {
        viewport.with_icon(std::sync::Arc::new(icon))
    } else {
        viewport
    };

    let options = eframe::NativeOptions {
        viewport,
        centered: true,
        ..Default::default()
    };

    eframe::run_native(
        "FN Launcher",
        options,
        Box::new(|cc| Ok(Box::new(LauncherApp::new(cc)))),
    )
}

/* =========================
 *  LOGIN (WebView2 only)
 * ========================= */

const LOGIN_URL: &str = "https://www.epicgames.com/id/login?redirectUrl=https%3A%2F%2Fwww.epicgames.com%2Fid%2Fapi%2Fredirect%3FclientId%3D34a02cf8f4414e29b15921876da36f9a%26responseType%3Dcode";

/// Tras iniciar sesión, Epic redirige a /id/api/redirect, que muestra un JSON con `authorizationCode`.
/// Se vigila la página y se envía el JSON una sola vez.
const LOGIN_JS: &str = r#"
(function () {
  if (window.__fnLogin) return;
  window.__fnLogin = true;
  var sent = false;
  setInterval(function () {
    if (sent || !location.hostname.endsWith('epicgames.com')) return;
    if (location.pathname.indexOf('/id/api/redirect') !== 0) return;
    var t = document.body ? document.body.innerText : '';
    if (/"authorizationCode"\s*:\s*"[^"]+"/.test(t)) { sent = true; window.ipc.postMessage(t); }
  }, 400);
})();
"#;

fn extract_auth_code(input: &str) -> Option<String> {
    let t = input.trim();
    if t.is_empty() {
        return None;
    }
    // La página de redirect de Epic devuelve JSON con authorizationCode.
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(t) {
        if let Some(code) = v.get("authorizationCode").and_then(|x| x.as_str()) {
            let code = code.trim();
            if !code.is_empty() && code != "null" {
                return Some(code.to_string());
            }
        }
    }
    // Fallback: intentar extraer el valor por patrón simple.
    if let Some(pos) = t.find("\"authorizationCode\"") {
        let rest = &t[pos..];
        if let Some(colon) = rest.find(':') {
            let after = rest[colon + 1..].trim_start();
            if let Some(stripped) = after.strip_prefix('"') {
                if let Some(end) = stripped.find('"') {
                    let code = &stripped[..end];
                    if !code.is_empty() {
                        return Some(code.to_string());
                    }
                }
            }
        }
    }
    // Último recurso: si parece un código suelto (sin llaves), usarlo tal cual.
    if !t.contains('{') && !t.contains(' ') && t.len() >= 8 {
        return Some(t.trim_matches('"').to_string());
    }
    None
}

/// Ruta del archivo temporal por el que el hijo --login entrega el código.
/// Nunca usamos stdout: evita que aparezca una consola con el token.
fn login_out_path() -> Option<std::path::PathBuf> {
    let args: Vec<String> = std::env::args().collect();
    args.iter()
        .position(|a| a == "--login-out")
        .and_then(|i| args.get(i + 1))
        .map(std::path::PathBuf::from)
}

fn write_login_result(path: &std::path::Path, line: &str) {
    let _ = std::fs::write(path, line);
}

fn run_login_mode() {
    let out_path = login_out_path();
    use tao::{
        dpi::LogicalSize,
        event::{Event, WindowEvent},
        event_loop::{ControlFlow, EventLoopBuilder},
        window::WindowBuilder,
    };
    use wry::WebViewBuilder;

    #[derive(Debug)]
    enum LoginEvent {
        GotCode(String),
    }

    let event_loop = EventLoopBuilder::<LoginEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    let window = match WindowBuilder::new()
        .with_title("Iniciar sesión en Epic Games")
        .with_inner_size(LogicalSize::new(520.0, 740.0))
        .build(&event_loop)
    {
        Ok(w) => w,
        Err(e) => {
            if let Some(p) = &out_path {
                write_login_result(p, &format!("ERR:No se pudo crear la ventana de login: {e}"));
            }
            std::process::exit(2);
        }
    };

    // Contexto WebView2 con carpeta de datos única por intento:
    // garantiza que el login de Epic no reutilice una sesión anterior.
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let data_dir = std::env::temp_dir().join(format!("fnlauncher-login-webview-{nonce}"));
    let _ = std::fs::create_dir_all(&data_dir);
    let mut web_ctx = wry::WebContext::new(Some(data_dir.clone()));

    // Copia del HWND para poder ocultar la ventana desde el handler de
    // navegación sin mover el Window (wry necesita tomarlo prestado).
    #[cfg(windows)]
    let hwnd = {
        use tao::rwh_06::{HasWindowHandle, RawWindowHandle};
        match window.window_handle() {
            Ok(h) => match h.as_raw() {
                RawWindowHandle::Win32(w) => w.hwnd.get() as *mut std::ffi::c_void,
                _ => std::ptr::null_mut(),
            },
            Err(_) => std::ptr::null_mut(),
        }
    };
    let _webview = match WebViewBuilder::with_web_context(&mut web_ctx)
        .with_url(LOGIN_URL)
        // Ocultar ANTES de navegar al redirect: Epic muestra ahí el token en
        // texto plano y no debe llegar a pintarse ni un frame.
        .with_navigation_handler(move |url| {
            if url.contains("/id/api/redirect") {
                #[cfg(windows)]
                unsafe {
                    #[link(name = "user32")]
                    extern "system" {
                        fn ShowWindow(h: *mut std::ffi::c_void, cmd: i32) -> i32;
                    }
                    ShowWindow(hwnd, 0); // SW_HIDE
                }
            }
            true
        })
        .with_initialization_script(LOGIN_JS)
        .with_ipc_handler(move |req| {
            let body = req.body().to_string();
            let _ = proxy.send_event(LoginEvent::GotCode(body));
        })
        .build(&window)
    {
        Ok(w) => w,
        Err(e) => {
            if let Some(p) = &out_path {
                write_login_result(p, &format!("ERR:No se pudo iniciar WebView2 para el login: {e}"));
            }
            std::process::exit(2);
        }
    };

    event_loop.run(move |event, _, cf| {
        *cf = ControlFlow::Wait;
        match event {
            Event::UserEvent(LoginEvent::GotCode(body)) => {
                // Extraer SOLO el código (una línea) para que el proceso padre lo lea fiable.
                match extract_auth_code(&body) {
                    Some(code) => {
                        // La página de redirect de Epic muestra el código en
                        // texto plano: ocultar la ventana antes de que se pinte.
                        window.set_visible(false);
                        if let Some(p) = &out_path {
                            write_login_result(p, &format!("CODE:{code}"));
                        }
                        *cf = ControlFlow::Exit;
                    }
                    None => {
                        if let Some(p) = &out_path {
                            write_login_result(p, "ERR:No se pudo leer el código de autorización de Epic.");
                        }
                        *cf = ControlFlow::Exit;
                    }
                }
            }
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                // Usuario cerró la ventana sin completar el login.
                if let Some(p) = &out_path {
                    write_login_result(p, "CANCELLED");
                }
                *cf = ControlFlow::Exit;
            }
            _ => {}
        }
    });
}

/* =========================
 *  APP (native UI)
 * ========================= */

#[derive(Clone, Debug)]
struct ProgressInfo {
    op_id: u64,
    op: String,
    pct: f32,
    eta: String,
    downloaded: f32,
    down: f32,
    disk: f32,
}

#[derive(Clone, Debug)]
enum AppMsg {
    Assets { bg: Option<Vec<u8>>, logo: Option<Vec<u8>> },
    State {
        logged: bool,
        user: String,
        installed: bool,
        version: String,
        path: String,
        settings: config::Config,
    },
    UpdateAvailable,
    Progress(ProgressInfo),
    Error(String),
    Playing(bool),
    LoginFinished(Result<(), String>),
    FolderPicked(String),
    OpFinished { op_id: u64, result: Result<(), String> },
    LauncherUpdateCheck { res: Result<Option<updater::LauncherUpdate>, String>, manual: bool },
    LauncherUpdateStatus(String),
    LauncherUpdateDone(Result<(), String>),
    EpicStatus(bool),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Screen {
    Loading,
    Ready,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Main,
    Settings,
    InstallWizard,
}

struct LauncherApp {
    tx: Sender<AppMsg>,
    rx: Receiver<AppMsg>,

    screen: Screen,
    view: View,

    // estado
    logged: bool,
    user: String,
    installed: bool,
    version: String,
    install_path: String,
    update_available: bool,
    playing: bool,
    busy_op: Option<String>,
    op_id: u64,
    paused: bool,
    resume_offset: f32,
    last_op: String,

    // Preferencias del asistente de instalación
    install_high_quality: bool,
    install_dlc_lego: bool,
    install_dlc_og: bool,
    install_all_dlcs: bool,

    // progreso
    pct: f32,
    eta: String,
    detail: String,

    // settings
    settings: config::Config,
    settings_draft: config::Config,

    // UI
    toast: Option<(String, Instant)>,
    connecting_login: bool,
    confirm_uninstall: bool,

    // actualizaciones del launcher
    launcher_update: Option<updater::LauncherUpdate>,
    launcher_update_busy: bool,
    launcher_update_status: Option<String>,
    update_notification: bool,
    update_dismissed_version: Option<String>,
    last_update_check: Instant,
    epic_online: Option<bool>,
    last_epic_status_check: Instant,

    // imágenes
    // nieve
    snowflakes: Vec<Snowflake>,

    bg_tex: Option<egui::TextureHandle>,
    logo_tex: Option<egui::TextureHandle>,
    bg_bytes: Option<Vec<u8>>,
    logo_bytes: Option<Vec<u8>>,
    has_burbank_font: bool,
}

impl LauncherApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let has_burbank_font = install_fonts(&cc.egui_ctx);
        setup_style(&cc.egui_ctx);

        let (tx, rx) = mpsc::channel();
        let cfg = config::load();
        let app = Self {
            tx: tx.clone(),
            rx,
            screen: Screen::Loading,
            view: View::Main,
            logged: false,
            user: String::new(),
            installed: false,
            version: String::new(),
            install_path: String::new(),
            update_available: false,
            playing: false,
            busy_op: None,
            op_id: 0,
            paused: false,
            resume_offset: 0.0,
            last_op: "install".into(),
            install_high_quality: false,
            install_dlc_lego: false,
            install_dlc_og: false,
            install_all_dlcs: false,
            pct: 0.0,
            eta: String::new(),
            detail: String::new(),
            settings: cfg.clone(),
            settings_draft: cfg.clone(),
            toast: None,
            connecting_login: false,
            confirm_uninstall: false,
            launcher_update: None,
            launcher_update_busy: false,
            launcher_update_status: None,
            update_notification: false,
            update_dismissed_version: None,
            last_update_check: Instant::now(),
            epic_online: None,
            last_epic_status_check: Instant::now(),
            snowflakes: new_snowflakes(),
            bg_tex: None,
            logo_tex: None,
            bg_bytes: None,
            logo_bytes: None,
            has_burbank_font,
        };

        // Carga inicial (assets + estado de cuenta/instalación) en segundo plano.
        std::thread::spawn(move || {
            let bg = load_asset_bytes(&["bg.jpg", "bg.png", "bg.webp"]);
            let logo = load_asset_bytes(&["logo.png", "logo.webp"]);
            let _ = tx.send(AppMsg::Assets { bg, logo });
            load_state(&tx);
        });

        // Comprobar si hay una versión nueva del launcher.
        if cfg.auto_update {
            let tx_up = app.tx.clone();
            std::thread::spawn(move || {
                let res = updater::check_latest();
                let _ = tx_up.send(AppMsg::LauncherUpdateCheck { res, manual: false });
            });
        }

        // Estado de los servicios de Epic en segundo plano.
        let tx_epic = app.tx.clone();
        std::thread::spawn(move || {
            let online = updater::epic_services_online().unwrap_or(false);
            let _ = tx_epic.send(AppMsg::EpicStatus(online));
        });

        app
    }

    fn toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now()));
    }

    fn poll_messages(&mut self, ctx: &egui::Context) {
        let mut got_msg = false;
        while let Ok(msg) = self.rx.try_recv() {
            got_msg = true;
            match msg {
                AppMsg::Assets { bg, logo } => {
                    self.bg_bytes = bg;
                    self.logo_bytes = logo;
                    self.ensure_textures(ctx);
                }
                AppMsg::State { logged, user, installed, version, path, settings } => {
                    self.connecting_login = false;
                    self.logged = logged;
                    self.user = user;
                    self.installed = installed;
                    self.version = version;
                    self.install_path = path;
                    self.settings = settings;
                    self.settings_draft = self.settings.clone();
                    self.update_available = false;
                    // No limpiar busy_op/paused aquí: un State atrasado (p. ej. pedido por
                    // una operación ya cancelada) hacía reaparecer «Instalar Fortnite»
                    // mientras la descarga nueva estaba en marcha. El estado de la
                    // operación lo gestionan start_op / OpFinished / pause_op / cancel_op.
                    self.screen = Screen::Ready;
                    ctx.request_repaint();
                    if self.installed {
                        self.check_update_async();
                    }
                }
                AppMsg::UpdateAvailable => {
                    self.update_available = true;
                }
                AppMsg::Progress(p) => {
                    // Ignorar progreso atrasado si ya se pausó/canceló (puede quedar en cola)
                    // o si pertenece a una operación anterior.
                    if self.busy_op.is_none() || self.paused || p.op_id != self.op_id {
                        continue;
                    }
                    self.screen = Screen::Ready;
                    self.last_op = p.op.clone();
                    self.busy_op = Some(p.op.clone());
                    // Legendary informa solo del porcentaje de la tanda actual;
                    // al reanudar se suma lo descargado antes de la pausa.
                    self.pct = if self.resume_offset > 0.0 {
                        self.resume_offset + p.pct * (100.0 - self.resume_offset) / 100.0
                    } else {
                        p.pct
                    };
                    self.eta = p.eta;
                    if p.downloaded > 0.0 {
                        self.detail = format!(
                            "Descargado {:.0} MiB · ↓ {:.1} MiB/s · disco {:.1} MiB/s",
                            p.downloaded, p.down, p.disk
                        );
                    } else {
                        self.detail.clear();
                    }
                }
                AppMsg::Error(e) => {
                    self.connecting_login = false;
                    self.busy_op = None;
                    self.paused = false;
                    self.toast(e);
                }
                AppMsg::Playing(on) => {
                    self.playing = on;
                    if !on {
                        // refrescar estado al salir del juego
                        self.refresh_state_async();
                    }
                }
                AppMsg::LoginFinished(res) => {
                    self.connecting_login = false;
                    match res {
                        Ok(()) => {
                            self.refresh_state_async();
                        }
                        Err(e) => {
                            if e != "cancelled" {
                                self.toast(e);
                            }
                            self.refresh_state_async();
                        }
                    }
                }
                AppMsg::FolderPicked(p) => {
                    self.settings_draft.install_dir = p;
                }
                AppMsg::OpFinished { op_id, result } => {
                    // Ignorar resultados de operaciones antiguas (p. ej. tras reanudar/cancelar).
                    if op_id != self.op_id {
                        continue;
                    }
                    match result {
                        Ok(()) => {
                            self.busy_op = None;
                            self.paused = false;
                            self.resume_offset = 0.0;
                            self.refresh_state_async();
                        }
                        Err(e) if e == "cancelled" => {
                            if self.paused {
                                // ya estamos en estado pausado
                            } else {
                                self.busy_op = None;
                                self.paused = false;
                                self.resume_offset = 0.0;
                                self.refresh_state_async();
                            }
                        }
                        Err(e) => {
                            self.busy_op = None;
                            self.paused = false;
                            self.resume_offset = 0.0;
                            self.toast(e);
                            self.refresh_state_async();
                        }
                    }
                }
                AppMsg::LauncherUpdateCheck { res, manual } => {
                    self.launcher_update_busy = false;
                    self.last_update_check = Instant::now();
                    match res {
                        Ok(Some(u)) => {
                            self.launcher_update_status = None;
                            // Avisar, pero no instalar hasta que el usuario lo confirme.
                            if manual || self.update_dismissed_version.as_deref() != Some(u.version.as_str()) {
                                self.update_notification = true;
                            }
                            self.toast(format!("Nueva versión disponible: v{}", u.version));
                            self.launcher_update = Some(u);
                        }
                        Ok(None) => {
                            self.launcher_update_status = None;
                            if manual {
                                self.toast(format!("Ya tienes la última versión (v{}).", updater::CURRENT_VERSION));
                            }
                        }
                        Err(e) => {
                            self.launcher_update_status = None;
                            updater::log_line(&format!("Error al comprobar actualizaciones: {e}"));
                            if manual {
                                self.toast(format!("No se pudo buscar actualizaciones: {e}"));
                            }
                        }
                    }
                }
                AppMsg::LauncherUpdateStatus(s) => {
                    self.launcher_update_status = Some(s);
                }
                AppMsg::EpicStatus(online) => {
                    self.epic_online = Some(online);
                    self.last_epic_status_check = Instant::now();
                    ctx.request_repaint();
                }
                AppMsg::LauncherUpdateDone(res) => {
                    self.launcher_update_busy = false;
                    self.launcher_update_status = None;
                    self.launcher_update = None;
                    match res {
                        Ok(()) => {
                            // El instalador cierra y reabre la app (/CLOSEAPPLICATIONS /RESTARTAPPLICATIONS).
                            self.toast("Actualizando el launcher…");
                        }
                        Err(e) => {
                            self.toast(format!("No se pudo actualizar el launcher: {e}"));
                        }
                    }
                }
            }
        }
        // Forzar repintado cuando llega un mensaje de fondo para que el botón
        // (p. ej. tras login) refleje el nuevo estado sin esperar a hover.
        if got_msg {
            ctx.request_repaint();
        }
    }

    fn ensure_textures(&mut self, ctx: &egui::Context) {
        if self.bg_tex.is_none() {
            if let Some(bytes) = self.bg_bytes.as_ref() {
                if let Some(img) = load_image(bytes) {
                    self.bg_tex = Some(ctx.load_texture("bg", img, egui::TextureOptions::LINEAR));
                }
            }
        }
        if self.logo_tex.is_none() {
            if let Some(bytes) = self.logo_bytes.as_ref() {
                if let Some(img) = load_image(bytes) {
                    self.logo_tex = Some(ctx.load_texture("logo", img, egui::TextureOptions::LINEAR));
                }
            }
        }
    }

    fn refresh_state_async(&self) {
        let tx = self.tx.clone();
        std::thread::spawn(move || load_state(&tx));
    }

    fn check_update_async(&self) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            if legendary::update_available() {
                let _ = tx.send(AppMsg::UpdateAvailable);
            }
        });
    }

    fn check_epic_status_async(&mut self) {
        self.last_epic_status_check = Instant::now();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let online = updater::epic_services_online().unwrap_or(false);
            let _ = tx.send(AppMsg::EpicStatus(online));
        });
    }

    fn check_launcher_update_async(&mut self) {
        self.check_launcher_update(false);
    }

    fn check_launcher_update(&mut self, manual: bool) {
        if self.launcher_update_busy {
            return;
        }
        self.launcher_update_busy = true;
        self.last_update_check = Instant::now();
        if manual {
            self.launcher_update_status = Some("Buscando actualizaciones…".into());
        }
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let res = updater::check_latest();
            let _ = tx.send(AppMsg::LauncherUpdateCheck { res, manual });
        });
    }

    /// Igual que la comprobación periódica, pero vuelve a mostrar el aviso
    /// aunque ya se hubiera pulsado "Más tarde" para esa versión.
    fn check_launcher_update_manual(&mut self) {
        self.update_dismissed_version = None;
        self.check_launcher_update(true);
    }

    fn start_launcher_update(&mut self) {
        if self.launcher_update_busy {
            return;
        }
        let Some(u) = self.launcher_update.clone() else { return };
        self.launcher_update_busy = true;
        let status = format!("Descargando launcher v{}…", u.version);
        self.launcher_update_status = Some(status.clone());
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(AppMsg::LauncherUpdateStatus(status));
            let res = updater::install(&u);
            let _ = tx.send(AppMsg::LauncherUpdateDone(res));
        });
    }

    fn start_login(&mut self) {
        if self.connecting_login {
            return;
        }
        self.connecting_login = true;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let res = do_login_flow();
            let _ = tx.send(AppMsg::LoginFinished(res));
        });
    }

    fn do_logout(&mut self) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            legendary::logout();
            load_state(&tx);
        });
    }

    fn start_op(&mut self, op: &str, dir: Option<String>) {
        // Reanudar también pasa por aquí: parar cualquier legendary sobrante y dejar
        // PAUSED=false antes de lanzar el nuevo. Se hace aquí, en el hilo de la UI,
        // para que un stop atrasado no pueda matar el proceso recién creado.
        let resuming = self.busy_op.is_some();
        let offset = if resuming { self.resume_offset } else { 0.0 };
        legendary::stop(false);
        let mut cfg = self.settings.clone();
        if let Some(d) = dir {
            cfg.install_dir = d;
            self.settings.install_dir = cfg.install_dir.clone();
            config::save(&cfg);
        }
        let op = op.to_string();
        self.op_id = self.op_id.wrapping_add(1);
        let op_id = self.op_id;
        self.busy_op = Some(op.clone());
        self.last_op = op.clone();
        self.paused = false;
        if !resuming {
            self.resume_offset = 0.0;
            self.pct = 0.0;
            self.eta.clear();
            self.detail.clear();
        } else {
            // Mostrar el porcentaje anterior hasta que llegue el primer dato
            // de la nueva tanda; ese dato se sumará a resume_offset.
            self.pct = offset;
        }
        let high_quality = self.install_high_quality;
        let dlc_lego = self.install_dlc_lego;
        let dlc_og = self.install_dlc_og;
        let all_dlcs = self.install_all_dlcs;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            // Si se pulsó Pausar/Cancelar justo antes, esperar aquí (fuera de la UI)
            // a que el proceso anterior haya salido del todo.
            legendary::wait_stop();
            let opn = op.clone();
            let txp = tx.clone();
            let mut on = move |pr: &legendary::Progress| {
                let _ = txp.send(AppMsg::Progress(ProgressInfo {
                    op_id,
                    op: opn.clone(),
                    pct: pr.pct,
                    eta: pr.eta.clone(),
                    downloaded: pr.downloaded,
                    down: pr.down,
                    disk: pr.disk,
                }));
            };
            let res = match op.as_str() {
                "install" => (|| -> Result<(), String> {
                    legendary::run_dl(
                        "install",
                        &legendary::install_args(&cfg.install_dir, high_quality, all_dlcs),
                        &cfg,
                        &mut on,
                    )?;
                    if !all_dlcs {
                        if dlc_lego {
                            legendary::run_dl_app(
                                "install",
                                legendary::DLC_LEGO,
                                &legendary::dlc_args(&cfg.install_dir),
                                &cfg,
                                &mut on,
                            )?;
                        }
                        if dlc_og {
                            legendary::run_dl_app(
                                "install",
                                legendary::DLC_OG,
                                &legendary::dlc_args(&cfg.install_dir),
                                &cfg,
                                &mut on,
                            )?;
                        }
                    }
                    Ok(())
                })(),
                "update" => legendary::run_dl("update", &[], &cfg, &mut on),
                "repair" => legendary::run_dl("repair", &[], &cfg, &mut on),
                _ => Err("Operación desconocida.".into()),
            };
            let _ = tx.send(AppMsg::OpFinished { op_id, result: res });
        });
    }
    fn pause_op(&mut self) {
        if self.busy_op.is_some() {
            // Marcar pausado antes de matar el proceso: si se hacía al revés,
            // el OpFinished("cancelled") del worker podía llegar antes y la UI
            // limpiaba el estado de pausa.
            self.resume_offset = self.pct;
            self.paused = true;
            // Detener en el hilo de la UI: en un hilo aparte podía ejecutarse
            // después de Reanudar y matar el proceso nuevo.
            legendary::stop(true);
        }
    }

    fn cancel_op(&mut self) {
        self.paused = false;
        self.busy_op = None;
        self.resume_offset = 0.0;
        self.pct = 0.0;
        self.eta.clear();
        self.detail.clear();
        legendary::stop(false);
        self.refresh_state_async();
    }

    fn play(&mut self) {
        let cfg = self.settings.clone();
        let tx = self.tx.clone();
        std::thread::spawn(move || match legendary::launch(&cfg) {
            Ok(mut child) => {
                let _ = tx.send(AppMsg::Playing(true));
                let _ = child.wait();
                let _ = tx.send(AppMsg::Playing(false));
            }
            Err(e) => {
                let _ = tx.send(AppMsg::Error(e));
            }
        });
    }

    fn uninstall(&mut self) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            if let Err(e) = legendary::uninstall() {
                let _ = tx.send(AppMsg::Error(e));
            }
            load_state(&tx);
        });
    }

    fn pick_folder(&self) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            if let Some(d) = rfd::FileDialog::new().pick_folder() {
                let _ = tx.send(AppMsg::FolderPicked(d.to_string_lossy().to_string()));
            }
        });
    }

    fn open_install_dir(&self) {
        if !self.install_path.is_empty() {
            let _ = open::that(&self.install_path);
        }
    }

    fn open_logs(&self) {
        let _ = open::that(config::logs_dir());
    }
}

/* =========================
 *  Helpers
 * ========================= */

fn load_state(tx: &Sender<AppMsg>) {
    if let Err(e) = legendary::ensure_binary() {
        let _ = tx.send(AppMsg::Error(e));
        return;
    }
    let cfg = config::load();
    match legendary::account() {
        Err(e) => {
            let _ = tx.send(AppMsg::Error(e));
        }
        Ok(None) => {
            let _ = tx.send(AppMsg::State {
                logged: false,
                user: String::new(),
                installed: false,
                version: String::new(),
                path: String::new(),
                settings: cfg,
            });
        }
        Ok(Some(user)) => {
            let inst = legendary::installed();
            let _ = tx.send(AppMsg::State {
                logged: true,
                user,
                installed: inst.is_some(),
                version: inst.as_ref().map(|i| i.version.clone()).unwrap_or_default(),
                path: inst.as_ref().map(|i| i.path.clone()).unwrap_or_default(),
                settings: cfg,
            });
        }
    }
}

fn load_asset_bytes(names: &[&str]) -> Option<Vec<u8>> {
    // 1) Arte externo junto al exe: permite cambiar el fondo sin recompilar.
    for n in names {
        let path = legendary::exe_dir().join("assets").join(n);
        if let Ok(bytes) = std::fs::read(&path) {
            return Some(bytes);
        }
    }
    // 2) Arte incluido en el binario: el fondo siempre aparece, incluso al
    //    ejecutar target\release\fn-launcher.exe sin carpeta assets al lado.
    for n in names {
        if *n == "bg.jpg" {
            return Some(include_bytes!("../assets/bg.jpg").to_vec());
        }
    }
    None
}

/// Familia personalizada usada únicamente por el título "FORTNITE".
const BURBANK_FAMILY: &str = "BurbankBigCondensed";
const BURBANK_KEY: &str = "BurbankBigCondensed";

/// Familia en negrita para el resto del texto del launcher.
const BOLD_KEY: &str = "LauncherBold";

/// Busca la fuente Burbank Big Condensed junto al ejecutable (instalación) y,
/// durante el desarrollo, también en `assets/fonts` del repositorio.
fn load_burbank_font_bytes() -> Option<Vec<u8>> {
    let names = [
        "BurbankBigCondensed-Bold.ttf",
        "BurbankBigCondensed-Bold.otf",
        "Burbank-Big-Condensed-Bold.ttf",
        "Burbank-Big-Condensed-Bold.otf",
        "BurbankBigCondensed.ttf",
        "BurbankBigCondensed.otf",
        "burbank.ttf",
        "burbank.otf",
    ];

    let mut dirs = vec![legendary::exe_dir().join("assets").join("fonts")];
    let dev_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("assets")
        .join("fonts");
    if !dirs.contains(&dev_dir) {
        dirs.push(dev_dir);
    }

    for dir in dirs {
        for name in names {
            if let Ok(bytes) = std::fs::read(dir.join(name)) {
                return Some(bytes);
            }
        }
        // Acepta cualquier .ttf/.otf con "burbank" en el nombre.
        if let Ok(entries) = std::fs::read_dir(&dir) {
            let mut found: Vec<_> = entries
                .filter_map(Result::ok)
                .filter(|e| {
                    let n = e.file_name().to_string_lossy().to_lowercase();
                    n.contains("burbank") && (n.ends_with(".ttf") || n.ends_with(".otf"))
                })
                .collect();
            found.sort_by_key(|e| e.file_name());
            for entry in found {
                if let Ok(bytes) = std::fs::read(entry.path()) {
                    return Some(bytes);
                }
            }
        }
    }
    None
}

/// Registra la fuente en egui. Devuelve `true` si se encontró el archivo.
/// Busca una fuente negrita del sistema (Segoe UI Bold en Windows 10/11).
fn load_bold_font_bytes() -> Option<Vec<u8>> {
    let candidates = [
        "C:\\Windows\\Fonts\\segoeuib.ttf",
        "C:\\Windows\\Fonts\\arialbd.ttf",
        "C:\\Windows\\Fonts\\calibrib.ttf",
    ];
    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            return Some(bytes);
        }
    }
    None
}

/// Registra la negrita para todo el texto y Burbank para el titulo.
/// Devuelve true si se encontro la fuente Burbank.
fn install_fonts(ctx: &egui::Context) -> bool {
    let mut fonts = egui::FontDefinitions::default();

    if let Some(bytes) = load_bold_font_bytes() {
        fonts.font_data.insert(
            BOLD_KEY.to_owned(),
            std::sync::Arc::new(egui::FontData::from_owned(bytes)),
        );
        // La negrita va primero en las familias por defecto: todo el texto la
        // usa salvo el titulo, que pide Burbank explicitamente.
        for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
            let entries = fonts.families.entry(family).or_default();
            entries.retain(|k| k != BOLD_KEY);
            entries.insert(0, BOLD_KEY.to_owned());
        }
    }

    let has_burbank = if let Some(bytes) = load_burbank_font_bytes() {
        fonts.font_data.insert(
            BURBANK_KEY.to_owned(),
            std::sync::Arc::new(egui::FontData::from_owned(bytes)),
        );
        fonts
            .families
            .entry(egui::FontFamily::Name(BURBANK_FAMILY.into()))
            .or_default()
            .push(BURBANK_KEY.to_owned());
        true
    } else {
        false
    };

    ctx.set_fonts(fonts);
    has_burbank
}

fn load_image(bytes: &[u8]) -> Option<egui::ColorImage> {
    let img = image::load_from_memory(bytes).ok()?.to_rgba8();
    let size = [img.width() as usize, img.height() as usize];
    let pixels = img.into_raw();
    Some(egui::ColorImage::from_rgba_unmultiplied(size, &pixels))
}

fn load_app_icon() -> Option<egui::IconData> {
    // Prefer embedded icon (always available), then external assets/icon.png.
    let bytes: Vec<u8> = std::fs::read(legendary::exe_dir().join("assets").join("icon.png"))
        .ok()
        .unwrap_or_else(|| include_bytes!("../assets/icon.png").to_vec());
    let img = image::load_from_memory(&bytes).ok()?.to_rgba8();
    let (width, height) = img.dimensions();
    Some(egui::IconData {
        rgba: img.into_raw(),
        width,
        height,
    })
}

/// Ejecuta el flujo de login en un proceso hijo (--login) para que WebView2
/// solo exista durante el login. Devuelve Ok(()) si se logueó, Err("cancelled") si se cerró.
fn do_login_flow() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let out_file = std::env::temp_dir().join(format!(
        "fnlauncher-login-{}-{nonce}.txt",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&out_file);

    let mut cmd = std::process::Command::new(exe);
    cmd.arg("--login").arg("--login-out").arg(&out_file);
    // Sin pipes ni consola: el token viaja solo por el archivo temporal.
    cmd.stdin(std::process::Stdio::null());
    cmd.stdout(std::process::Stdio::null());
    cmd.stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW (por seguridad)
    }

    let status = cmd.status().map_err(|e| format!("No se pudo abrir el login: {e}"))?;
    let result = std::fs::read_to_string(&out_file).unwrap_or_default();
    let _ = std::fs::remove_file(&out_file);

    // Buscar la línea CODE: (el hijo escribe solo el código, una línea)
    for line in result.lines() {
        if let Some(rest) = line.strip_prefix("CODE:") {
            let raw = rest.trim().to_string();
            let code = extract_auth_code(&raw).unwrap_or(raw);
            if code.is_empty() {
                return Err("Código vacío.".into());
            }
            return legendary::login(&code);
        }
        if line.trim() == "CANCELLED" {
            return Err("cancelled".into());
        }
    }

    // Si no hubo CODE, mirar el error informado por el proceso hijo.
    for line in result.lines() {
        if let Some(rest) = line.strip_prefix("ERR:") {
            return Err(rest.trim().to_string());
        }
    }

    // Último recurso: extraer el código del propio archivo.
    if let Some(code) = extract_auth_code(&result) {
        return legendary::login(&code);
    }

    if !status.success() {
        let msg = result.trim();
        if msg.is_empty() {
            return Err("El proceso de login falló.".into());
        }
        return Err(msg.to_string());
    }

    Err("cancelled".into())
}

fn setup_style(ctx: &egui::Context) {
    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = egui::vec2(10.0, 10.0);
    style.spacing.button_padding = egui::vec2(18.0, 10.0);
    style.visuals.window_corner_radius = egui::CornerRadius::same(12);
    style.visuals.widgets.noninteractive.corner_radius = egui::CornerRadius::same(8);
    style.visuals.widgets.inactive.corner_radius = egui::CornerRadius::same(10);
    style.visuals.widgets.hovered.corner_radius = egui::CornerRadius::same(10);
    style.visuals.widgets.active.corner_radius = egui::CornerRadius::same(10);
    style.visuals.dark_mode = true;
    ctx.set_style(style);
}

/* =========================
 *  UI
 * ========================= */

impl eframe::App for LauncherApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_messages(ctx);
        self.ensure_textures(ctx);

        // Comprobar nuevas versiones del launcher mientras la app está abierta.
        if self.settings.auto_update
            && self.screen == Screen::Ready
            && self.last_update_check.elapsed() >= Duration::from_secs(15 * 60)
        {
            self.check_launcher_update_async();
        }

        // Estado de los servicios de Epic cada 3 minutos.
        if self.last_epic_status_check.elapsed() >= Duration::from_secs(3 * 60) {
            self.check_epic_status_async();
        }

        // Nieve: solo dentro de la ventana navideǭa y si el usuario la activǭ.
        let snow_on = self.settings.snow && snow_season_active();
        if snow_on {
            ctx.request_repaint();
            let dt = ctx.input(|i| i.stable_dt.min(0.1));
            let t = ctx.input(|i| i.time);
            for f in &mut self.snowflakes {
                f.y += f.speed * dt;
                f.x += 0.012 * (t as f32 + f.phase).sin() * dt;
                if f.y > 1.05 {
                    f.y = -0.05;
                    f.x = (f.x + 0.618) % 1.0;
                }
                if f.x < 0.0 {
                    f.x += 1.0;
                } else if f.x > 1.0 {
                    f.x -= 1.0;
                }
            }
        }

        // Fondo
        let panel_frame = egui::Frame::new().fill(egui::Color32::from_rgb(10, 9, 28));
        egui::CentralPanel::default().frame(panel_frame).show(ctx, |ui| {
            let rect = ui.max_rect();
            paint_background(ui, rect, self.bg_tex.as_ref());

            // Contenido
            let margin = 48.0;
            let content = rect.shrink2(egui::vec2(margin, 28.0));
            let mut ui2 = ui.new_child(egui::UiBuilder::new().max_rect(content));
            self.ui_main(&mut ui2, content);
            if snow_on {
                let t = ctx.input(|i| i.time);
                self.paint_snow(ui, t);
            }
        });

        // Ventanas modales (nativas)
        self.ui_install_wizard(ctx);
        self.ui_settings(ctx);
        self.ui_update_notification(ctx);

        // Toast
        if let Some((msg, at)) = self.toast.clone() {
            if at.elapsed() < Duration::from_secs(6) {
                egui::Area::new(egui::Id::new("toast"))
                    .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -40.0))
                    .show(ctx, |ui| {
                        egui::Frame::new()
                            .fill(egui::Color32::from_rgba_unmultiplied(120, 20, 40, 220))
                            .corner_radius(egui::CornerRadius::same(18))
                            .stroke(egui::Stroke::new(1.0f32, egui::Color32::from_rgb(255, 120, 140)))
                            .inner_margin(egui::Margin::symmetric(18i8, 10i8))
                            .show(ui, |ui| {
                                ui.label(egui::RichText::new(msg).color(egui::Color32::WHITE).size(14.0));
                            });
                    });
                ctx.request_repaint_after(Duration::from_millis(200));
            } else {
                self.toast = None;
            }
        }

        // Repaint mientras hay trabajo en curso / login conectando
        if self.busy_op.is_some() || self.connecting_login || self.screen == Screen::Loading {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
        if self.settings.auto_update
            || self.update_notification
            || self.launcher_update_status.is_some()
        {
            ctx.request_repaint_after(Duration::from_secs(60));
        }
    }
}

fn paint_background(ui: &mut egui::Ui, rect: egui::Rect, bg: Option<&egui::TextureHandle>) {
    let painter = ui.painter_at(rect);
    if let Some(tex) = bg {
        let tex_size = tex.size_vec2();
        // cover
        let scale = (rect.width() / tex_size.x).max(rect.height() / tex_size.y);
        let size = tex_size * scale;
        let img_rect = egui::Rect::from_center_size(rect.center(), size);
        painter.image(tex.id(), img_rect, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), egui::Color32::from_gray(160));
    } else {
        painter.rect_filled(rect, 0u8, egui::Color32::from_rgb(11, 10, 36));
    }

    // Sombreado continuo para legibilidad. Se genera como una malla con la
    // opacidad interpolada en cada vértice: así no hay rectángulos con bordes
    // rectos que hagan parecer la imagen dividida o cortada.
    let mut mesh = egui::epaint::Mesh::default();
    let cols = 48usize;
    let rows = 28usize;

    fn smoothstep(t: f32) -> f32 {
        let t = t.clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    }

    for j in 0..=rows {
        let ty = j as f32 / rows as f32;
        let y = egui::lerp(rect.min.y..=rect.max.y, ty);
        for i in 0..=cols {
            let tx = i as f32 / cols as f32;
            let x = egui::lerp(rect.min.x..=rect.max.x, tx);

            let top = 0.42 * smoothstep((0.34 - ty) / 0.34);
            let bottom = 0.55 * smoothstep((ty - 0.42) / 0.58);
            let left = 0.26 * smoothstep((0.62 - tx) / 0.62) * smoothstep((ty - 0.12) / 0.50);
            let alpha = (1.0 - (1.0 - top) * (1.0 - bottom) * (1.0 - left)).min(0.72);

            mesh.colored_vertex(
                egui::pos2(x, y),
                egui::Color32::from_rgba_unmultiplied(6, 5, 22, (alpha * 255.0) as u8),
            );
        }
    }

    let stride = (cols + 1) as u32;
    for j in 0..rows as u32 {
        for i in 0..cols as u32 {
            let a = j * stride + i;
            let b = a + 1;
            let c = a + stride;
            let d = c + 1;
            mesh.add_triangle(a, b, c);
            mesh.add_triangle(b, d, c);
        }
    }
    painter.add(egui::Shape::mesh(mesh));
}

impl LauncherApp {
    fn ui_main(&mut self, ui: &mut egui::Ui, rect: egui::Rect) {
        // Header
        let header_h = 42.0;
        let header_rect = egui::Rect::from_min_max(rect.min, egui::pos2(rect.max.x, rect.min.y + header_h));
        ui.scope_builder(egui::UiBuilder::new().max_rect(header_rect), |ui| {
            ui.horizontal(|ui| {
                pill_label(ui, "FN LAUNCHER");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if self.logged {
                        if pill_button(ui, "Salir").clicked() {
                            self.do_logout();
                        }
                        if pill_button(ui, "Opciones").clicked() {
                            self.settings_draft = self.settings.clone();
                            self.confirm_uninstall = false;
                            self.view = View::Settings;
                        }

                        pill_label(ui, &format!("Conectado como {}", self.user));
                    }
                });
            });
        });

        // Footer
        let footer_h = 28.0;
        let footer_rect = egui::Rect::from_min_max(egui::pos2(rect.min.x, rect.max.y - footer_h), rect.max);
        ui.scope_builder(egui::UiBuilder::new().max_rect(footer_rect), |ui| {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("FN LAUNCHER - LANZADOR EXCLUSIVO FORTNITE").size(12.0).color(egui::Color32::from_rgb(170, 168, 205)));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let (label, color) = match self.epic_online {
                        Some(true) => (
                            "SERVICIOS DE EPIC CONECTADOS",
                            egui::Color32::from_rgb(0, 226, 100),
                        ),
                        Some(false) => (
                            "SERVICIOS DE EPIC DESCONECTADOS",
                            egui::Color32::from_rgb(255, 96, 112),
                        ),
                        None => (
                            "COMPROBANDO SERVICIOS DE EPIC",
                            egui::Color32::from_rgb(255, 205, 110),
                        ),
                    };
                    let response = ui.label(
                        egui::RichText::new(label).size(12.0).strong().color(color),
                    );
                    response.on_hover_text("Estado según status.epicgames.com");
                    ui.add_space(6.0);
                    let (dot_rect, _) = ui.allocate_exact_size(
                        egui::vec2(9.0, 9.0),
                        egui::Sense::hover(),
                    );
                    ui.painter().circle_filled(dot_rect.center(), 4.0, color);
                });
            });
        });

        // Hero (abajo-izquierda) con rect fijo: la posición no depende de la
        // altura del frame anterior, así los botones no "saltan" al arrancar.
        let hero_bottom = rect.max.y - footer_h - 18.0;
        // La línea de MB/velocidad añade altura al progreso: reservar sitio
        // suficiente para que los botones nunca caigan sobre el footer.
        let hero_h = 360.0;
        let hero_top = (rect.min.y + header_h + 8.0).max(hero_bottom - hero_h);
        let hero_rect = egui::Rect::from_min_max(
            egui::pos2(rect.min.x + 16.0, hero_top),
            egui::pos2(rect.min.x + 736.0, hero_bottom),
        );
        ui.scope_builder(egui::UiBuilder::new().max_rect(hero_rect), |ui| {
            ui.set_max_width(720.0);
            ui.spacing_mut().item_spacing.y = 8.0;
            self.ui_hero(ui);
        });
    }

    /// Título del hero: usa Burbank cuando está disponible y mantiene el estilo
    /// anterior como fallback si el archivo de fuente no se encuentra.
    fn fortnite_title(&self, size: f32) -> egui::RichText {
        if self.has_burbank_font {
            egui::RichText::new("FORTNITE")
                .font(egui::FontId::new(size, egui::FontFamily::Name(BURBANK_FAMILY.into())))
                .color(egui::Color32::WHITE)
        } else {
            egui::RichText::new("FORTNITE")
                .size(size)
                .strong()
                .italics()
                .color(egui::Color32::WHITE)
        }
    }

    fn ui_hero(&mut self, ui: &mut egui::Ui) {
        let cyan = egui::Color32::from_rgb(79, 216, 255);
        let muted = egui::Color32::from_rgb(155, 154, 192);

        if self.screen == Screen::Loading {
            ui.label(egui::RichText::new("CARGANDO…").color(cyan).size(13.0).strong());
            ui.add_space(4.0);
            ui.label(self.fortnite_title(96.0));
            ui.add_space(4.0);
            ui.label(egui::RichText::new("Preparando el launcher.").size(15.0).color(muted));
            return;
        }

        let (eyebrow, hint) = if !self.logged {
            (
                "EPIC GAMES · INICIA SESIÓN".to_string(),
                if self.connecting_login {
                    "Detectando tu cuenta de Epic Games…".to_string()
                } else {
                    "Inicia sesión en la cuenta de Epic.".to_string()
                },
            )
        } else if self.installed {
            let mut h = if self.update_available {
                "Hay una actualización disponible · ".to_string()
            } else {
                String::new()
            };
            if !self.version.is_empty() {
                h.push_str(&format!("Versión {}", self.version));
            }
            ("EPIC GAMES · INSTALADO".to_string(), h)
        } else {
            (
                "EPIC GAMES · LISTO PARA INSTALAR".to_string(),
                "Se abrirá el asistente de instalación para elegir la carpeta y el idioma.".to_string(),
            )
        };

        // Orden natural (arriba -> abajo): eyebrow, título/logo, subtítulo, acciones, hint
        ui.label(egui::RichText::new(eyebrow).color(cyan).size(13.0).strong());
        ui.add_space(2.0);

        // Logo o título
        if let Some(tex) = self.logo_tex.as_ref() {
            let size = tex.size_vec2();
            let max_w = 520.0;
            let max_h = 130.0;
            let scale = (max_w / size.x).min(max_h / size.y).min(1.0);
            let draw = size * scale;
            ui.add(egui::Image::new(tex).fit_to_exact_size(draw));
        } else {
            ui.label(self.fortnite_title(96.0));
        }

        ui.add_space(2.0);
        ui.label(egui::RichText::new("GRATIS · BATTLE ROYALE").size(15.0).color(muted));
        ui.add_space(14.0);

        // Acciones / progreso
        if let Some(op) = self.busy_op.clone() {
            self.ui_progress(ui, &op);
        } else {
            self.ui_actions(ui);
        }

        // No mostrar el texto de ayuda mientras hay una operación en curso.
        if self.busy_op.is_none() && !hint.is_empty() {
            ui.add_space(10.0);
            ui.add(egui::Label::new(
                egui::RichText::new(&hint).size(14.0).color(egui::Color32::from_rgb(160, 158, 196)),
            ).wrap());
        }

        if let Some(status) = self.launcher_update_status.clone() {
            ui.add_space(6.0);
            ui.label(egui::RichText::new(status).size(13.0).color(cyan));
        } else if let Some(u) = self.launcher_update.clone() {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                let notes = if u.notes.is_empty() {
                    "Sin notas para esta versión.".to_string()
                } else {
                    u.notes.clone()
                };
                ui.label(
                    egui::RichText::new(format!("Launcher v{} disponible", u.version))
                        .size(13.0)
                        .color(egui::Color32::from_rgb(255, 210, 120)),
                )
                .on_hover_text(notes);
                if secondary_button(ui, "Actualizar launcher").clicked() {
                    self.start_launcher_update();
                }
            });
        }
    }

    fn ui_actions(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if !self.logged {
                let label = if self.connecting_login { "CONECTANDO CON EPIC…" } else { "INICIAR SESIÓN CON EPIC" };
                let btn = primary_button(ui, label, !self.connecting_login);
                if btn.clicked() {
                    self.start_login();
                }
            } else if self.installed {
                if self.playing {
                    let _ = primary_button(ui, "EN EJECUCIÓN…", false);
                } else {
                    if primary_button(ui, "JUGAR FORTNITE", true).clicked() {
                        self.play();
                    }
                }
                if self.update_available && !self.playing {
                    if secondary_button(ui, "ACTUALIZAR").clicked() {
                        self.start_op("update", None);
                    }
                }
            } else {
                if primary_button(ui, "INSTALAR FORTNITE", true).clicked() {
                    self.settings_draft = self.settings.clone();
                    self.view = View::InstallWizard;
                }
            }
        });
    }

    fn ui_progress(&mut self, ui: &mut egui::Ui, op: &str) {
        let cyan = egui::Color32::from_rgb(79, 216, 255);
        let title = if self.paused { "EN PAUSA" } else { op_label(op) };
        ui.label(egui::RichText::new(title).color(cyan).size(13.0).strong());
        ui.add_space(6.0);

        // Barra de progreso
        let bar_w = 420.0;
        let (rect, _) = ui.allocate_exact_size(egui::vec2(bar_w, 10.0), egui::Sense::hover());
        ui.painter().rect_filled(rect, 5u8, egui::Color32::from_rgba_unmultiplied(255, 255, 255, 36));
        let fill_w = (bar_w * (self.pct / 100.0)).clamp(0.0, bar_w);
        if fill_w > 0.0 {
            let fill = egui::Rect::from_min_size(rect.min, egui::vec2(fill_w, 10.0));
            let c = self.settings.progress_color;
            ui.painter().rect_filled(fill, 5u8, egui::Color32::from_rgb(c[0], c[1], c[2]));
        }

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(format!("{:.1}%", self.pct)).color(egui::Color32::from_rgb(207, 205, 240)).size(14.0));
            ui.add_space(220.0);
            if !self.eta.is_empty() {
                ui.label(egui::RichText::new(format!("Quedan {}", self.eta)).color(egui::Color32::from_rgb(207, 205, 240)).size(14.0));
            }
        });
        // Ocupa su línea aunque esté vacía: así los botones no “bajan”
        // cuando aparece el texto de MB descargados / velocidad.
        ui.label(egui::RichText::new(&self.detail).size(13.0).color(egui::Color32::from_rgb(169, 167, 207)));

        ui.add_space(10.0);
        ui.horizontal(|ui| {
            if self.paused {
                if secondary_button(ui, "Reanudar").clicked() {
                    let op = self.last_op.clone();
                    self.start_op(&op, None);
                }
            } else {
                if secondary_button(ui, "Pausar").clicked() {
                    self.pause_op();
                }
            }
            if secondary_button(ui, "Cancelar").clicked() {
                self.cancel_op();
            }
        });
    }

    fn paint_snow(&self, ui: &egui::Ui, t: f64) {
        let rect = ui.max_rect();
        for f in &self.snowflakes {
            let x = rect.min.x + (f.x + 0.015 * (t as f32 + f.phase).sin()) * rect.width();
            let y = rect.min.y + f.y * rect.height();
            ui.painter().circle_filled(
                egui::pos2(x, y),
                f.radius,
                egui::Color32::from_white_alpha(f.alpha),
            );
        }
    }

    fn ui_install_wizard(&mut self, ctx: &egui::Context) {
        if self.view != View::InstallWizard {
            return;
        }
        let mut open = true;
        egui::Window::new("Instalar Fortnite")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .open(&mut open)
            .show(ctx, |ui| {
                ui.set_min_width(440.0);
                ui.label(egui::RichText::new("Elige dónde instalarlo y el idioma del juego.").color(egui::Color32::from_rgb(155, 154, 192)));
                ui.add_space(8.0);

                ui.label(egui::RichText::new("CARPETA").size(11.0).color(egui::Color32::from_rgb(79, 216, 255)).strong());
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.settings_draft.install_dir).desired_width(300.0));
                    if ui.button("Examinar").clicked() {
                        self.pick_folder();
                    }
                });

                ui.add_space(6.0);
                ui.label(egui::RichText::new("IDIOMA").size(11.0).color(egui::Color32::from_rgb(79, 216, 255)).strong());
                lang_combo(ui, "lang_wiz", &mut self.settings_draft.language);

                ui.add_space(8.0);
                ui.label(egui::RichText::new("CALIDAD").size(11.0).color(egui::Color32::from_rgb(79, 216, 255)).strong());
                ui.horizontal(|ui| {
                    ui.radio_value(&mut self.install_high_quality, false, "Baja calidad");
                    ui.radio_value(&mut self.install_high_quality, true, "Alta calidad");
                });

                ui.add_space(8.0);
                ui.label(egui::RichText::new("DLC").size(11.0).color(egui::Color32::from_rgb(79, 216, 255)).strong());
                ui.checkbox(&mut self.install_all_dlcs, "Instalar todos los DLC");
                ui.horizontal(|ui| {
                    ui.add_enabled(
                        !self.install_all_dlcs,
                        egui::Checkbox::new(&mut self.install_dlc_lego, "LEGO Fortnite"),
                    );
                    ui.add_enabled(
                        !self.install_all_dlcs,
                        egui::Checkbox::new(&mut self.install_dlc_og, "Fortnite OG"),
                    );
                });
                if self.install_all_dlcs {
                    ui.label(egui::RichText::new("Se instalarán todos los DLC disponibles.").size(12.0).color(egui::Color32::from_rgb(155, 154, 192)));
                }

                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    if ui.button("Cancelar").clicked() {
                        self.view = View::Main;
                    }
                    if primary_button(ui, "Instalar", true).clicked() {
                        let dir = self.settings_draft.install_dir.clone();
                        let lang = self.settings_draft.language.clone();
                        self.settings.language = lang.clone();
                        self.settings.install_dir = dir.clone();
                        config::save(&self.settings);
                        self.view = View::Main;
                        self.start_op("install", Some(dir));
                    }
                });
            });
        if !open {
            self.view = View::Main;
        }
    }

    fn ui_update_notification(&mut self, ctx: &egui::Context) {
        if !self.update_notification {
            return;
        }
        let Some(u) = self.launcher_update.clone() else {
            self.update_notification = false;
            return;
        };

        let mut open = true;
        egui::Window::new("Nueva versión del launcher")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .open(&mut open)
            .show(ctx, |ui| {
                ui.set_min_width(440.0);
                ui.label(
                    egui::RichText::new(format!(
                        "Hay una versión nueva disponible: v{}",
                        u.version
                    ))
                    .size(16.0)
                    .strong(),
                );
                ui.add_space(6.0);
                let notes = if u.notes.is_empty() {
                    "Sin notas para esta versión.".to_string()
                } else {
                    u.notes.clone()
                };
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(notes)
                            .size(13.0)
                            .color(egui::Color32::from_rgb(155, 154, 192)),
                    )
                    .wrap(),
                );
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    if secondary_button(ui, "Más tarde").clicked() {
                        self.update_dismissed_version = Some(u.version.clone());
                        self.update_notification = false;
                    }
                    if primary_button(ui, "Actualizar ahora", true).clicked() {
                        self.update_notification = false;
                        self.start_launcher_update();
                    }
                });
                if let Some(status) = self.launcher_update_status.clone() {
                    ui.add_space(8.0);
                    ui.label(
                        egui::RichText::new(status)
                            .size(12.0)
                            .color(egui::Color32::from_rgb(79, 216, 255)),
                    );
                }
            });
        if !open {
            self.update_notification = false;
        }
    }
    fn ui_settings(&mut self, ctx: &egui::Context) {
        if self.view != View::Settings {
            return;
        }
        let mut open = true;
        egui::Window::new("Opciones")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .open(&mut open)
            .show(ctx, |ui| {
                ui.set_min_width(500.0);
                ui.label(egui::RichText::new("Ajustes de descarga y lanzamiento de Fortnite.").color(egui::Color32::from_rgb(155, 154, 192)));
                ui.add_space(8.0);

                ui.label(egui::RichText::new("IDIOMA").size(11.0).color(egui::Color32::from_rgb(79, 216, 255)).strong());
                lang_combo(ui, "lang_set", &mut self.settings_draft.language);

                ui.add_space(6.0);
                ui.checkbox(&mut self.settings_draft.skip_version_check, "Omitir comprobación de versión al jugar");
                ui.checkbox(&mut self.settings_draft.auto_update, "Comprobar actualizaciones del launcher automáticamente");

                if snow_season_active() {
                    ui.checkbox(&mut self.settings_draft.snow, "Nieve");
                }

                ui.add_space(6.0);
                ui.label(egui::RichText::new("COLOR DE LA BARRA DE DESCARGA").size(11.0).color(egui::Color32::from_rgb(79, 216, 255)).strong());
                ui.horizontal(|ui| {
                    color_wheel(ui, &mut self.settings_draft.progress_color);
                    ui.vertical(|ui| {
                        let c = self.settings_draft.progress_color;
                        ui.label(egui::RichText::new(format!("#{:02X}{:02X}{:02X}", c[0], c[1], c[2])).size(16.0).strong());
                        ui.add_space(4.0);
                        let (h, s, v) = rgb_to_hsv(c);
                        let mut bright = v;
                        if ui.add(egui::Slider::new(&mut bright, 0.25..=1.0).text("Brillo")).changed() {
                            self.settings_draft.progress_color = hsv_to_rgb(h, s, bright);
                        }
                        ui.add_space(4.0);
                        let (preview, _) = ui.allocate_exact_size(egui::vec2(180.0, 12.0), egui::Sense::hover());
                        ui.painter().rect_filled(preview, 5u8, egui::Color32::from_rgb(c[0], c[1], c[2]));
                        if ui.button("Restablecer morado").clicked() {
                            self.settings_draft.progress_color = config::default_progress_color();
                        }
                    });
                });

                ui.add_space(6.0);
                ui.label(egui::RichText::new("ARGUMENTOS DE LANZAMIENTO").size(11.0).color(egui::Color32::from_rgb(79, 216, 255)).strong());
                ui.add(egui::TextEdit::singleline(&mut self.settings_draft.launch_args).desired_width(460.0).hint_text("-windowed"));

                ui.add_space(10.0);
                ui.separator();
                ui.add_space(6.0);

                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(format!("Launcher v{}", updater::CURRENT_VERSION))
                            .size(12.0)
                            .color(egui::Color32::from_rgb(155, 154, 192)),
                    );
                    if ui.button("Buscar actualizaciones").clicked() {
                        self.check_launcher_update_manual();
                    }
                });

                if self.installed {
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("Abrir carpeta del juego").clicked() { self.open_install_dir(); }
                        if ui.button("Abrir registros").clicked() { self.open_logs(); }
                        if ui.button("Reparar archivos").clicked() {
                            self.view = View::Main;
                            self.start_op("repair", None);
                        }
                        let uninstall_label = if self.confirm_uninstall { "¿Seguro? Pulsa de nuevo" } else { "Desinstalar" };
                        let btn = egui::Button::new(egui::RichText::new(uninstall_label).color(egui::Color32::from_rgb(255, 160, 170)));
                        if ui.add(btn).clicked() {
                            if self.confirm_uninstall {
                                self.confirm_uninstall = false;
                                self.view = View::Main;
                                self.uninstall();
                            } else {
                                self.confirm_uninstall = true;
                            }
                        }
                    });
                    ui.add_space(6.0);
                }

                ui.horizontal(|ui| {
                    if ui.button("Cerrar").clicked() {
                        self.view = View::Main;
                    }
                    if primary_button(ui, "Guardar", true).clicked() {
                        self.settings = self.settings_draft.clone();
                        config::save(&self.settings);
                        self.view = View::Main;
                    }
                });
            });
        if !open {
            self.view = View::Main;
        }
    }

}

/* =========================
 *  Small UI widgets
 * ========================= */

/// RGB a HSV: tono en grados, saturación y valor en 0..=1.
fn rgb_to_hsv(c: [u8; 3]) -> (f32, f32, f32) {
    let r = c[0] as f32 / 255.0;
    let g = c[1] as f32 / 255.0;
    let b = c[2] as f32 / 255.0;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    let h = if d <= f32::EPSILON {
        0.0
    } else if max == r {
        60.0 * ((g - b) / d).rem_euclid(6.0)
    } else if max == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    (h, if max <= 0.0 { 0.0 } else { d / max }, max)
}

/// HSV a RGB de 8 bits.
fn hsv_to_rgb(h: f32, s: f32, v: f32) -> [u8; 3] {
    let h = h.rem_euclid(360.0) / 60.0;
    let c = v * s;
    let x = c * (1.0 - (h % 2.0 - 1.0).abs());
    let m = v - c;
    let (r, g, b) = if h < 1.0 {
        (c, x, 0.0)
    } else if h < 2.0 {
        (x, c, 0.0)
    } else if h < 3.0 {
        (0.0, c, x)
    } else if h < 4.0 {
        (0.0, x, c)
    } else if h < 5.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };
    let byte = |n: f32| ((n + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    [byte(r), byte(g), byte(b)]
}

/// Rueda de color: el ángulo elige el tono y la distancia al centro la saturación.
fn color_wheel(ui: &mut egui::Ui, color: &mut [u8; 3]) {
    let size = 156.0;
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::click_and_drag());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let center = rect.center();
    let radius = size * 0.36;
    let (hue, sat, val) = rgb_to_hsv(*color);

    // 120 círculos solapados dibujan el anillo de tonos.
    for i in 0..120 {
        let a = i as f32 * std::f32::consts::TAU / 120.0;
        let rgb = hsv_to_rgb(i as f32 * 3.0, 1.0, 1.0);
        ui.painter().circle_filled(
            center + egui::vec2(a.cos(), a.sin()) * radius,
            9.5,
            egui::Color32::from_rgb(rgb[0], rgb[1], rgb[2]),
        );
    }
    // Centro con el color elegido y marcador de la posición actual.
    ui.painter().circle_filled(center, radius - 12.0, egui::Color32::from_rgb(color[0], color[1], color[2]));
    ui.painter().circle_stroke(center, radius - 12.0, egui::Stroke::new(1.0_f32, egui::Color32::from_white_alpha(110)));
    let a = hue.to_radians();
    let marker = center + egui::vec2(a.cos(), a.sin()) * radius * (0.45 + 0.55 * sat);
    ui.painter().circle_stroke(marker, 6.0, egui::Stroke::new(2.0_f32, egui::Color32::WHITE));

    if resp.clicked() || resp.dragged() {
        if let Some(pos) = ui.input(|i| i.pointer.latest_pos()) {
            let d = pos - center;
            if d.length() > 2.0 {
                let new_hue = d.y.atan2(d.x).to_degrees().rem_euclid(360.0);
                let new_sat = (d.length() / radius).clamp(0.0, 1.0);
                *color = hsv_to_rgb(new_hue, new_sat, val);
            }
        }
    }
}

fn pill_label(ui: &mut egui::Ui, text: &str) {
    egui::Frame::new()
        .fill(egui::Color32::from_rgba_unmultiplied(18, 16, 48, 150))
        .stroke(egui::Stroke::new(1.0f32, egui::Color32::from_rgba_unmultiplied(165, 155, 255, 70)))
        .corner_radius(egui::CornerRadius::same(18))
        .inner_margin(egui::Margin::symmetric(14i8, 6i8))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).color(egui::Color32::WHITE).size(13.0).strong());
        });
}

fn pill_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    let btn = egui::Button::new(egui::RichText::new(text).color(egui::Color32::WHITE).size(13.0))
        .fill(egui::Color32::from_rgba_unmultiplied(18, 16, 48, 150))
        .stroke(egui::Stroke::new(1.0f32, egui::Color32::from_rgba_unmultiplied(165, 155, 255, 70)))
        .corner_radius(egui::CornerRadius::same(18));
    ui.add(btn)
}

fn primary_button(ui: &mut egui::Ui, text: &str, enabled: bool) -> egui::Response {
    let btn = egui::Button::new(
        egui::RichText::new(text).color(egui::Color32::WHITE).size(20.0).strong(),
    )
    .fill(ICON_BG)
    .stroke(egui::Stroke::new(1.0f32, egui::Color32::from_rgba_unmultiplied(255, 220, 255, 140)))
    .corner_radius(egui::CornerRadius::same(12))
    .min_size(egui::vec2(220.0, 54.0));
    ui.add_enabled(enabled, btn)
}

fn secondary_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    let btn = egui::Button::new(egui::RichText::new(text).color(egui::Color32::WHITE).size(14.0))
        .fill(egui::Color32::from_rgba_unmultiplied(208, 111, 204, 70))
        .stroke(egui::Stroke::new(1.0f32, egui::Color32::from_rgba_unmultiplied(255, 220, 255, 70)))
        .corner_radius(egui::CornerRadius::same(10))
        .min_size(egui::vec2(0.0, 36.0));
    ui.add(btn)
}

fn op_label(op: &str) -> &'static str {
    match op {
        "install" => "INSTALANDO FORTNITE",
        "update" => "ACTUALIZANDO FORTNITE",
        "repair" => "REPARANDO ARCHIVOS",
        _ => "TRABAJANDO",
    }
}

fn lang_combo(ui: &mut egui::Ui, id: &str, value: &mut String) {
    let label = match value.as_str() {
        "es-MX" => "Español (México)",
        "en" => "English",
        "fr" => "Français",
        "de" => "Deutsch",
        "it" => "Italiano",
        "pt-BR" => "Português (Brasil)",
        "ja" => "日本語",
        _ => "Español",
    };
    egui::ComboBox::from_id_salt(id)
        .selected_text(label)
        .show_ui(ui, |ui| {
            ui.selectable_value(value, "es".into(), "Español");
            ui.selectable_value(value, "es-MX".into(), "Español (México)");
            ui.selectable_value(value, "en".into(), "English");
            ui.selectable_value(value, "fr".into(), "Français");
            ui.selectable_value(value, "de".into(), "Deutsch");
            ui.selectable_value(value, "it".into(), "Italiano");
            ui.selectable_value(value, "pt-BR".into(), "Português (Brasil)");
            ui.selectable_value(value, "ja".into(), "日本語");
        });
}

#[cfg(test)]
mod snow_tests {
    use super::*;

    #[test]
    fn temporada_nieve() {
        assert!(!snow_season_active_at(12, 18, 23 * 60 + 59));
        assert!(!snow_season_active_at(12, 19, 18 * 60 + 14));
        assert!(snow_season_active_at(12, 19, 18 * 60 + 15));
        assert!(snow_season_active_at(12, 20, 12 * 60));
        assert!(snow_season_active_at(1, 5, 12 * 60));
        assert!(snow_season_active_at(1, 6, 19 * 60 + 59));
        assert!(!snow_season_active_at(1, 6, 20 * 60));
        assert!(!snow_season_active_at(11, 19, 18 * 60 + 15));
    }

    #[test]
    fn fecha_desde_epoch() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(-1), (1969, 12, 31));
    }
}