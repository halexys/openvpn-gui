// OpenVPN GUI: one binary. As a user it is the GUI; through pkexec it is the root
// helper that runs openvpn (`--helper`), the installer (`--setup`) or stops a stray
// openvpn (`--kill-openvpn PID`).
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod helper;
mod ovpn;
mod setup;
mod store;
mod tray;
mod vpn;

use serde::Serialize;
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use store::{Data, Profile, Proxy, Settings};
use tauri::{AppHandle, Emitter, Manager, Runtime, State, WindowEvent};
use tauri_plugin_dialog::DialogExt;
use vpn::{Notice, Request, Snapshot, Vpn};

struct AppState {
    data: Mutex<Data>,
    vpn: Arc<Vpn>,
}
type Shared = Arc<AppState>;

static HANDLE: OnceLock<AppHandle> = OnceLock::new();

#[derive(Serialize)]
struct View {
    snap: Snapshot,
    data: Data,
    installed: bool,
    outdated: bool,
    others: Vec<i32>,
}

fn view(st: &AppState) -> View {
    View {
        snap: st.vpn.snapshot(),
        data: st.data.lock().unwrap().clone(),
        installed: setup::installed(),
        outdated: setup::outdated(),
        others: st.vpn.others(),
    }
}

fn refresh_tray(app: &AppHandle) {
    let st = app.state::<Shared>().inner().clone();
    let h = app.clone();
    let _ = app.run_on_main_thread(move || {
        let snap = st.vpn.snapshot();
        let data = st.data.lock().unwrap().clone();
        tray::refresh(&h, &snap, &data);
    });
}

/// Builds a connect request from the saved selection. Data lock is released on return.
fn request(st: &AppState) -> Result<Request, String> {
    let d = st.data.lock().unwrap();
    let profile = d.current_profile().cloned().ok_or("No hay perfiles: importa un .ovpn")?;
    Ok(Request { proxy: d.proxy(&d.last_proxy_id).cloned(), settings: d.settings.clone(), profile })
}

pub fn on_tray_menu<R: Runtime>(app: &AppHandle<R>, id: &str) {
    let Some(h) = HANDLE.get().cloned() else { return };
    let st = h.state::<Shared>().inner().clone();
    match id {
        "open" => tray::show_main(app),
        "up" => match request(&st) {
            Ok(r) => st.vpn.connect(r),
            Err(e) => eprintln!("{e}"),
        },
        "down" => st.vpn.disconnect(),
        "quit" => quit(h.clone()),
        p if p.starts_with("px:") => {
            let _ = select_proxy_inner(&st, &p[3..]);
            let _ = h.emit("data", st.data.lock().unwrap().clone());
            refresh_tray(&h);
        }
        _ => {}
    }
}

fn quit(app: AppHandle) {
    let st = app.state::<Shared>().inner().clone();
    std::thread::spawn(move || {
        // let openvpn remove routes and DNS before we go
        st.vpn.shutdown(Duration::from_secs(6));
        app.exit(0);
    });
}

// ---------- commands ----------

#[tauri::command]
fn get_state(st: State<Shared>) -> View {
    view(&st)
}

#[tauri::command]
fn get_log(st: State<Shared>) -> Vec<String> {
    st.vpn.log()
}

#[tauri::command]
fn connect(st: State<Shared>) -> Result<(), String> {
    let r = request(&st)?;
    st.vpn.connect(r);
    Ok(())
}

#[tauri::command]
fn disconnect(st: State<Shared>) {
    st.vpn.disconnect();
}

/// Reconnect with the new selection if a tunnel is up or coming up.
fn apply_selection(st: &AppState) {
    if st.vpn.busy() {
        if let Ok(r) = request(st) {
            st.vpn.connect(r);
        }
    }
}

#[tauri::command]
fn select_profile(app: AppHandle, st: State<Shared>, id: String) -> Result<View, String> {
    {
        let mut d = st.data.lock().unwrap();
        let p = d.profile(&id).cloned().ok_or("perfil no encontrado")?;
        d.last_profile_id = id;
        if !p.proxy_id.is_empty() && d.proxy(&p.proxy_id).is_some() {
            d.last_proxy_id = p.proxy_id;
        }
        d.save()?;
    }
    apply_selection(&st);
    refresh_tray(&app);
    Ok(view(&st))
}

fn select_proxy_inner(st: &AppState, id: &str) -> Result<(), String> {
    {
        let mut d = st.data.lock().unwrap();
        if !id.is_empty() && d.proxy(id).is_none() {
            return Err("proxy no encontrado".into());
        }
        d.last_proxy_id = id.to_string();
        d.save()?;
    }
    apply_selection(st);
    Ok(())
}

#[tauri::command]
fn select_proxy(app: AppHandle, st: State<Shared>, id: String) -> Result<View, String> {
    select_proxy_inner(&st, &id)?;
    refresh_tray(&app);
    Ok(view(&st))
}

#[derive(Serialize)]
struct ImportResult {
    name: String,
    imported: ovpn::Imported,
}

#[tauri::command]
async fn import_ovpn(app: AppHandle) -> Result<Option<ImportResult>, String> {
    let picked = app.dialog().file().set_title("Importar perfil OpenVPN").add_filter("OpenVPN", &["ovpn", "conf"]).blocking_pick_file();
    let Some(fp) = picked else { return Ok(None) };
    let path = fp.into_path().map_err(|e| e.to_string())?;
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let imported = ovpn::import(&text, path.parent());
    if !imported.content.lines().any(|l| matches!(ovpn::tokens(l).first().map(String::as_str), Some("remote" | "--remote"))) {
        return Err("Ese archivo no parece un perfil OpenVPN (no tiene «remote»)".into());
    }
    let name = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "perfil".into());
    Ok(Some(ImportResult { name, imported }))
}

#[tauri::command]
fn save_profile(app: AppHandle, st: State<Shared>, mut profile: Profile) -> Result<View, String> {
    if profile.name.trim().is_empty() {
        return Err("Ponle un nombre".into());
    }
    {
        let mut d = st.data.lock().unwrap();
        if profile.id.is_empty() {
            profile.id = store::new_id();
        }
        match d.profiles.iter_mut().find(|p| p.id == profile.id) {
            Some(p) => {
                // the edit sheet may not resend the (large) config
                if profile.ovpn_content.is_empty() {
                    profile.ovpn_content = std::mem::take(&mut p.ovpn_content);
                }
                *p = profile.clone();
            }
            None => {
                if profile.ovpn_content.is_empty() {
                    return Err("Falta el .ovpn".into());
                }
                d.profiles.push(profile.clone());
            }
        }
        if d.last_profile_id.is_empty() || d.profile(&d.last_profile_id).is_none() {
            d.last_profile_id = profile.id.clone();
        }
        d.save()?;
    }
    refresh_tray(&app);
    Ok(view(&st))
}

#[tauri::command]
fn delete_profile(app: AppHandle, st: State<Shared>, id: String) -> Result<View, String> {
    {
        let mut d = st.data.lock().unwrap();
        d.profiles.retain(|p| p.id != id);
        if d.last_profile_id == id {
            d.last_profile_id = d.profiles.first().map(|p| p.id.clone()).unwrap_or_default();
        }
        d.save()?;
    }
    refresh_tray(&app);
    Ok(view(&st))
}

#[tauri::command]
fn save_proxy(app: AppHandle, st: State<Shared>, mut proxy: Proxy) -> Result<View, String> {
    if proxy.name.trim().is_empty() || proxy.host.trim().is_empty() {
        return Err("Faltan nombre o host".into());
    }
    if !proxy.port.trim().is_empty() && proxy.port.trim().parse::<u16>().is_err() {
        return Err("Puerto inválido".into());
    }
    if !matches!(proxy.auth_type.as_str(), "" | "basic" | "ntlm") {
        proxy.auth_type.clear();
    }
    {
        let mut d = st.data.lock().unwrap();
        if proxy.id.is_empty() {
            proxy.id = store::new_id();
        }
        match d.proxies.iter_mut().find(|p| p.id == proxy.id) {
            Some(p) => *p = proxy,
            None => d.proxies.push(proxy),
        }
        d.save()?;
    }
    refresh_tray(&app);
    Ok(view(&st))
}

#[tauri::command]
fn delete_proxy(app: AppHandle, st: State<Shared>, id: String) -> Result<View, String> {
    {
        let mut d = st.data.lock().unwrap();
        d.proxies.retain(|p| p.id != id);
        if d.last_proxy_id == id {
            d.last_proxy_id.clear();
        }
        for p in d.profiles.iter_mut().filter(|p| p.proxy_id == id) {
            p.proxy_id.clear();
        }
        d.save()?;
    }
    refresh_tray(&app);
    Ok(view(&st))
}

#[tauri::command]
fn save_settings(st: State<Shared>, settings: Settings) -> Result<View, String> {
    {
        let mut d = st.data.lock().unwrap();
        d.settings = settings;
        d.save()?;
    }
    Ok(view(&st))
}

fn pkexec(args: &[&str]) -> Result<(), String> {
    let exe = setup::helper_exe();
    let out = Command::new("pkexec").arg(exe).args(args).output().map_err(|e| format!("pkexec: {e}"))?;
    match out.status.code() {
        Some(0) => Ok(()),
        Some(126) | Some(127) => Err("Permiso denegado".into()),
        _ => Err(String::from_utf8_lossy(&out.stderr).trim().to_string()),
    }
}

#[tauri::command]
async fn install(app: AppHandle) -> Result<View, String> {
    // always the running binary: that is what gets installed (or updated)
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let out = Command::new("pkexec").arg(me).arg("--setup").output().map_err(|e| format!("pkexec: {e}"))?;
    match out.status.code() {
        Some(0) => {}
        Some(126) | Some(127) => return Err("Permiso denegado".into()),
        _ => return Err(String::from_utf8_lossy(&out.stderr).trim().to_string()),
    }
    setup::write_desktop_entry();
    let st = app.state::<Shared>().inner().clone();
    Ok(view(&st))
}

#[tauri::command]
async fn kill_other(app: AppHandle, pid: i32) -> Result<View, String> {
    pkexec(&["--kill-openvpn", &pid.to_string()])?;
    std::thread::sleep(Duration::from_millis(300));
    let st = app.state::<Shared>().inner().clone();
    Ok(view(&st))
}

#[tauri::command]
fn hide_window(app: AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.hide();
    }
}

#[tauri::command]
fn quit_app(app: AppHandle) {
    quit(app);
}

// ---------- single instance ----------

fn sock_path() -> std::path::PathBuf {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").unwrap_or_else(|| "/tmp".into());
    std::path::PathBuf::from(dir).join("openvpn-gui.sock")
}

/// None (after asking the running one to show itself) if another instance is up.
fn claim_instance(show: bool) -> Option<std::os::unix::net::UnixListener> {
    use std::io::Write;
    use std::os::unix::net::{UnixListener, UnixStream};
    let p = sock_path();
    if let Ok(mut s) = UnixStream::connect(&p) {
        let _ = s.write_all(if show { b"show\n" } else { b"noop\n" });
        return None;
    }
    let _ = std::fs::remove_file(&p);
    UnixListener::bind(&p).ok()
}

fn serve_instance(app: AppHandle, l: std::os::unix::net::UnixListener) {
    std::thread::spawn(move || {
        use std::io::Read;
        for mut s in l.incoming().flatten() {
            let _ = s.set_read_timeout(Some(Duration::from_millis(300)));
            let mut buf = [0u8; 16];
            let n = s.read(&mut buf).unwrap_or(0);
            if buf[..n].starts_with(b"show") {
                let h = app.clone();
                let _ = app.run_on_main_thread(move || tray::show_main(&h));
            }
        }
    });
}

// ---------- entry ----------

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("--helper") => std::process::exit(helper::run()),
        Some("--kill-openvpn") => std::process::exit(helper::kill_openvpn(args.get(2).map(String::as_str).unwrap_or(""))),
        Some("--setup") => std::process::exit(match setup::run() {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("{e}");
                1
            }
        }),
        _ => {}
    }
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("openvpn-gui: no ejecutes la interfaz como root");
        std::process::exit(1);
    }
    let start_hidden = args.iter().any(|a| a == "--tray");
    let Some(listener) = claim_instance(!start_hidden) else { return };

    if setup::installed() {
        setup::write_desktop_entry();
    }
    let data = Data::load();
    let auto = data.settings.connect_on_start && data.current_profile().is_some();

    let vpn = Vpn::new(|n| {
        let Some(app) = HANDLE.get() else { return };
        match n {
            Notice::Log(line) => {
                let _ = app.emit("log", line);
            }
            Notice::State(s) => {
                let _ = app.emit("vpn", &s);
                static LAST: Mutex<String> = Mutex::new(String::new());
                let key = format!("{}|{}|{}|{}", s.phase, s.detail, s.ip, s.error);
                let mut last = LAST.lock().unwrap();
                if *last != key {
                    *last = key;
                    refresh_tray(app);
                }
            }
        }
    });
    let shared: Shared = Arc::new(AppState { data: Mutex::new(data), vpn });

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(shared.clone())
        .invoke_handler(tauri::generate_handler![
            get_state, get_log, connect, disconnect, select_profile, select_proxy, import_ovpn, save_profile, delete_profile, save_proxy,
            delete_proxy, save_settings, install, kill_other, hide_window, quit_app
        ])
        .setup(move |app| {
            let h = app.handle().clone();
            let _ = HANDLE.set(h.clone());
            {
                let d = shared.data.lock().unwrap().clone();
                tray::create(&h, &shared.vpn.snapshot(), &d)?;
            }
            serve_instance(h.clone(), listener);
            if !start_hidden {
                tray::show_main(&h);
            }
            if auto {
                if let Ok(r) = request(&shared) {
                    shared.vpn.connect(r);
                }
            }
            Ok(())
        })
        .on_window_event(|w, ev| {
            if let WindowEvent::CloseRequested { api, .. } = ev {
                api.prevent_close();
                let _ = w.hide();
            }
        })
        .build(tauri::generate_context!())
        .expect("error building OpenVPN GUI")
        .run(|app, ev| {
            // session logout / SIGTERM through the event loop: take the tunnel down cleanly
            if let tauri::RunEvent::ExitRequested { api, code, .. } = ev {
                let st = app.state::<Shared>().inner().clone();
                if code.is_none() && st.vpn.busy() {
                    api.prevent_exit();
                    quit(app.clone());
                }
            }
        });
}
