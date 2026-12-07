// OpenVPN GUI: one binary. As a user it is the GUI; through pkexec it is the root
// helper that runs openvpn (`--helper`), the installer (`--setup`) or stops a stray
// openvpn (`--kill-openvpn PID`).
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod ap;
mod helper;
mod ovpn;
mod setup;
mod split;
mod store;
mod tray;
mod vpn;

use serde::Serialize;
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use store::{Data, Profile, Proxy, Settings};
use tauri::{AppHandle, Emitter, Manager, Runtime, State};
use tauri_plugin_dialog::DialogExt;
use vpn::{Notice, Request, Snapshot, Vpn};

struct AppState {
    data: Mutex<Data>,
    vpn: Arc<Vpn>,
    ap: ap::Ap,
    ap_view: Mutex<ap::ApView>,
    /// the access point was turned on by "encender con la VPN": turn it off with the VPN
    ap_auto: std::sync::atomic::AtomicBool,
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
    ap: ap::ApView,
}

fn view(st: &AppState) -> View {
    View {
        ap: st.ap_view.lock().unwrap().clone(),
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
        let ap = st.ap_view.lock().unwrap().clone();
        tray::refresh(&h, &snap, &data, &ap);
    });
}

/// Builds a connect request from the saved selection. Data lock is released on return.
fn request(st: &AppState) -> Result<Request, String> {
    let d = st.data.lock().unwrap();
    let profile = d.current_profile().cloned().ok_or("No hay perfiles: importa un .ovpn")?;
    Ok(Request { proxy: d.proxy(&d.last_proxy_id).cloned(), settings: d.settings.clone(), split_known: d.split_known.clone(), profile })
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
        "ap" => {
            let on = !st.ap_view.lock().unwrap().active;
            std::thread::spawn(move || {
                if let Err(e) = ap_switch(&h, &st, on) {
                    if e == "NOCONFIG" {
                        // nothing configured yet: open the window on the access point view
                        let h2 = h.clone();
                        let _ = h.run_on_main_thread(move || tray::show_main(&h2));
                        let _ = h.emit("ap-setup", ());
                    } else {
                        let _ = h.emit("toast", e);
                    }
                }
            });
        }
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

// ---------- access point ----------

/// Turns the access point on/off (blocking: run off the main thread) and refreshes at once.
fn ap_switch(app: &AppHandle, st: &AppState, on: bool) -> Result<(), String> {
    st.ap_auto.store(false, std::sync::atomic::Ordering::SeqCst);
    let r = ap::set_on(on);
    ap_refresh(app, st);
    r
}

fn ap_refresh(app: &AppHandle, st: &AppState) {
    let v = st.ap.poll();
    let changed_tray = {
        let mut cur = st.ap_view.lock().unwrap();
        let tray_changed = cur.active != v.active || cur.clients.iter().filter(|c| c.online).count() != v.clients.iter().filter(|c| c.online).count();
        let changed = *cur != v;
        *cur = v.clone();
        if changed {
            let _ = app.emit("ap", &v);
        }
        tray_changed
    };
    if changed_tray {
        refresh_tray(app);
    }
}

fn spawn_ap_poller(app: AppHandle, st: Shared) {
    if !st.ap_view.lock().unwrap().available {
        return;
    }
    std::thread::spawn(move || loop {
        ap_refresh(&app, &st);
        let active = st.ap_view.lock().unwrap().active;
        std::thread::sleep(Duration::from_secs(if active { 2 } else { 4 }));
    });
}

/// "Encender con la VPN": on when the tunnel comes up; off when the user ends it, but
/// only if we were the ones who turned it on. Reconnects leave it alone.
fn ap_follow_vpn(app: &AppHandle, prev: &str, phase: &str) {
    let st = app.state::<Shared>().inner().clone();
    let wanted = st.data.lock().unwrap().settings.ap_with_vpn;
    let up = phase == "connected" && prev != "connected";
    let down = matches!(phase, "idle" | "error") && !matches!(prev, "idle" | "error");
    let h = app.clone();
    if up && wanted && st.ap_view.lock().unwrap().available && !st.ap_view.lock().unwrap().active {
        std::thread::spawn(move || match ap::set_on(true) {
            Ok(()) => {
                st.ap_auto.store(true, std::sync::atomic::Ordering::SeqCst);
                ap_refresh(&h, &st);
            }
            Err(e) => {
                let _ = h.emit("toast", format!("Punto de acceso: {}", if e == "NOCONFIG" { "configúralo primero".into() } else { e }));
            }
        });
    } else if down && st.ap_auto.swap(false, std::sync::atomic::Ordering::SeqCst) {
        std::thread::spawn(move || {
            let _ = ap::set_on(false);
            ap_refresh(&h, &st);
        });
    }
}

#[tauri::command]
async fn ap_set(app: AppHandle, on: bool) -> Result<ap::ApView, String> {
    let st = app.state::<Shared>().inner().clone();
    ap_switch(&app, &st, on)?;
    let v = st.ap_view.lock().unwrap().clone();
    Ok(v)
}

#[tauri::command]
async fn ap_config() -> ap::ApConfig {
    ap::config()
}

#[tauri::command]
async fn ap_save(app: AppHandle, ssid: String, password: String) -> Result<ap::ApView, String> {
    let st = app.state::<Shared>().inner().clone();
    ap::save_config(&ssid, &password)?;
    ap_refresh(&app, &st);
    let v = st.ap_view.lock().unwrap().clone();
    Ok(v)
}

#[tauri::command]
fn rename_client(app: AppHandle, st: State<Shared>, mac: String, name: String) -> Result<View, String> {
    {
        let mut d = st.data.lock().unwrap();
        let name = name.trim().chars().take(40).collect::<String>();
        if name.is_empty() {
            d.client_names.remove(&mac);
        } else {
            d.client_names.insert(mac, name);
        }
        d.save()?;
        let _ = app.emit("data", d.clone());
    }
    Ok(view(&st))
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

/// Changes the split list, saves it and, if a tunnel is up, applies it right away.
fn split_change(st: &AppState, f: impl FnOnce(&mut Settings) -> Result<(), String>) -> Result<View, String> {
    let spec = {
        let mut d = st.data.lock().unwrap();
        f(&mut d.settings)?;
        let kept: Vec<String> = d.settings.split.clone();
        d.split_known.retain(|k, _| kept.contains(k));
        d.save()?;
        vpn::split_spec(&d.settings, &d.split_known)
    };
    st.vpn.update_split(spec);
    Ok(view(st))
}

#[tauri::command]
fn split_add(st: State<Shared>, text: String) -> Result<View, String> {
    let e = split::Entry::parse(&text).ok_or("Escribe un dominio (example.com) o un rango (203.0.113.0/24)")?;
    split_change(&st, |s| {
        let t = e.text();
        if !s.split.contains(&t) {
            s.split.push(t);
        }
        Ok(())
    })
}

#[tauri::command]
fn split_remove(st: State<Shared>, text: String) -> Result<View, String> {
    split_change(&st, |s| {
        s.split.retain(|x| *x != text);
        Ok(())
    })
}

#[tauri::command]
fn split_private(st: State<Shared>, on: bool) -> Result<View, String> {
    split_change(&st, |s| {
        s.split_private = on;
        Ok(())
    })
}

#[tauri::command]
fn save_settings(st: State<Shared>, settings: Settings) -> Result<View, String> {
    {
        let mut d = st.data.lock().unwrap();
        // the split list has its own commands; a stale copy from the UI must not undo them
        let (sp, pr) = (d.settings.split.clone(), d.settings.split_private);
        d.settings = Settings { split: sp, split_private: pr, ..settings };
        d.save()?;
        if setup::installed() {
            setup::set_autostart(d.settings.autostart);
        }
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
    let st = app.state::<Shared>().inner().clone();
    setup::write_desktop_entry(st.data.lock().unwrap().settings.autostart);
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
    tray::close_main(&app);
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

    let data = Data::load();
    if setup::installed() {
        setup::write_desktop_entry(data.settings.autostart);
    }
    let auto = data.settings.connect_on_start && data.current_profile().is_some();

    let vpn = Vpn::new(|n| {
        let Some(app) = HANDLE.get() else { return };
        match n {
            Notice::Log(line) => {
                let _ = app.emit("log", line);
            }
            Notice::SplitIp(dom, ip) => {
                let st = app.state::<Shared>();
                let mut d = st.data.lock().unwrap();
                if d.settings.split.contains(&dom) {
                    let list = d.split_known.entry(dom).or_default();
                    if !list.contains(&ip) {
                        list.push(ip);
                        if list.len() > 32 {
                            list.remove(0);
                        }
                        let _ = d.save();
                    }
                }
            }
            Notice::State(s) => {
                let _ = app.emit("vpn", &s);
                static PHASE: Mutex<&'static str> = Mutex::new("idle");
                let prev = std::mem::replace(&mut *PHASE.lock().unwrap(), s.phase);
                if prev != s.phase {
                    ap_follow_vpn(app, prev, s.phase);
                }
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
    let ap = ap::Ap::new();
    let ap_view = ap.poll();
    let shared: Shared = Arc::new(AppState {
        data: Mutex::new(data),
        vpn,
        ap,
        ap_view: Mutex::new(ap_view),
        ap_auto: std::sync::atomic::AtomicBool::new(false),
    });

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(shared.clone())
        .invoke_handler(tauri::generate_handler![
            get_state, get_log, connect, disconnect, select_profile, select_proxy, import_ovpn, save_profile, delete_profile, save_proxy,
            delete_proxy, save_settings, install, kill_other, hide_window, quit_app, ap_set, ap_config, ap_save, rename_client,
            split_add, split_remove, split_private
        ])
        .setup(move |app| {
            let h = app.handle().clone();
            let _ = HANDLE.set(h.clone());
            {
                let d = shared.data.lock().unwrap().clone();
                let apv = shared.ap_view.lock().unwrap().clone();
                tray::create(&h, &shared.vpn.snapshot(), &d, &apv)?;
            }
            serve_instance(h.clone(), listener);
            spawn_ap_poller(h.clone(), shared.clone());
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
        .build(tauri::generate_context!())
        .expect("error building OpenVPN GUI")
        .run(|app, ev| {
            // Closing the window destroys it; with no windows left Tauri asks to exit with
            // no code. We live in the tray: only `quit` (app.exit) really ends the app.
            if let tauri::RunEvent::ExitRequested { api, code: None, .. } = ev {
                let _ = app;
                api.prevent_exit();
            }
        });
}
