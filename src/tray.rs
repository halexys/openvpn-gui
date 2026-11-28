//! Tray icon: a shield coloured by tunnel state, with connect/disconnect and proxy menu.

use crate::ap::ApView;
use crate::store::Data;
use crate::vpn::Snapshot;
use tauri::image::Image;
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, Runtime};

pub const TRAY_ID: &str = "main";
const S: u32 = 64;

pub fn color(phase: &str) -> [u8; 3] {
    match phase {
        "connected" => [0x2F, 0xD0, 0x8A],
        "connecting" | "reconnecting" | "disconnecting" => [0xFF, 0xB5, 0x47],
        "error" => [0xFF, 0x5D, 0x5D],
        _ => [0x8A, 0x94, 0xA3],
    }
}

/// Shield outline, filled when connected, hollow otherwise.
pub fn shield(rgb: [u8; 3], filled: bool) -> Image<'static> {
    let mut px = vec![0u8; (S * S * 4) as usize];
    let inside = |x: f32, y: f32, shrink: f32| -> bool {
        let (cx, top, mid, bot) = (32.0, 6.0 + shrink, 34.0, 60.0 - shrink * 1.4);
        let half = 24.0 - shrink;
        if y < top || y > bot {
            return false;
        }
        // top edge dips slightly toward the corners
        let top_at = top + ((x - cx).abs() / half) * 4.0;
        if y < top_at {
            return false;
        }
        let w = if y <= mid { half } else { half * (1.0 - ((y - mid) / (bot - mid)).powf(1.6)) };
        (x - cx).abs() <= w
    };
    for y in 0..S {
        for x in 0..S {
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            let on = if filled { inside(fx, fy, 0.0) } else { inside(fx, fy, 0.0) && !inside(fx, fy, 6.0) };
            if on {
                let i = ((y * S + x) * 4) as usize;
                px[i..i + 4].copy_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
            }
        }
    }
    Image::new_owned(px, S, S)
}

fn status_text(s: &Snapshot) -> String {
    match s.phase {
        "connected" if !s.ip.is_empty() => format!("Conectado · {}", s.ip),
        "connected" => "Conectado".into(),
        "connecting" => format!("Conectando… {}", s.detail),
        "reconnecting" => "Reconectando…".into(),
        "disconnecting" => "Cortando…".into(),
        "error" => format!("Error: {}", s.error),
        _ => "Desconectado".into(),
    }
}

fn menu<R: Runtime>(app: &AppHandle<R>, s: &Snapshot, d: &Data, ap: &ApView) -> tauri::Result<Menu<R>> {
    let m = Menu::new(app)?;
    m.append(&MenuItem::with_id(app, "status", status_text(s), false, None::<&str>)?)?;
    let up = !matches!(s.phase, "idle" | "error");
    m.append(&MenuItem::with_id(app, if up { "down" } else { "up" }, if up { "Cortar" } else { "Conectar" }, !d.profiles.is_empty(), None::<&str>)?)?;
    m.append(&PredefinedMenuItem::separator(app)?)?;
    let cur = &d.last_proxy_id;
    m.append(&CheckMenuItem::with_id(app, "px:", "Sin proxy", true, cur.is_empty(), None::<&str>)?)?;
    for p in &d.proxies {
        m.append(&CheckMenuItem::with_id(app, format!("px:{}", p.id), &p.name, true, *cur == p.id, None::<&str>)?)?;
    }
    if ap.available {
        m.append(&PredefinedMenuItem::separator(app)?)?;
        let n = ap.clients.iter().filter(|c| c.online).count();
        let label = match (ap.active, n) {
            (false, _) => "Punto de acceso".to_string(),
            (true, 1) => "Punto de acceso · 1 cliente".to_string(),
            (true, n) => format!("Punto de acceso · {n} clientes"),
        };
        m.append(&CheckMenuItem::with_id(app, "ap", label, true, ap.active, None::<&str>)?)?;
    }
    m.append(&PredefinedMenuItem::separator(app)?)?;
    m.append(&MenuItem::with_id(app, "open", "Abrir ventana", true, None::<&str>)?)?;
    m.append(&MenuItem::with_id(app, "quit", "Salir", true, None::<&str>)?)?;
    Ok(m)
}

pub fn create<R: Runtime>(app: &AppHandle<R>, s: &Snapshot, d: &Data, ap: &ApView) -> tauri::Result<()> {
    TrayIconBuilder::with_id(TRAY_ID)
        .icon(shield(color(s.phase), s.phase == "connected"))
        .tooltip(format!("OpenVPN · {}", status_text(s)))
        .menu(&menu(app, s, d, ap)?)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, ev| crate::on_tray_menu(app, ev.id.as_ref()))
        .on_tray_icon_event(|t, ev| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = ev {
                show_main(t.app_handle());
            }
        })
        .build(app)?;
    Ok(())
}

/// Rebuilds icon, tooltip and menu. Called only when phase/IP/proxies change.
pub fn refresh<R: Runtime>(app: &AppHandle<R>, s: &Snapshot, d: &Data, ap: &ApView) {
    if let Some(t) = app.tray_by_id(TRAY_ID) {
        let _ = t.set_icon(Some(shield(color(s.phase), s.phase == "connected")));
        let _ = t.set_tooltip(Some(format!("OpenVPN · {}", status_text(s))));
        if let Ok(m) = menu(app, s, d, ap) {
            let _ = t.set_menu(Some(m));
        }
    }
}

/// Shows the window, creating it if needed. The window is destroyed (not hidden) when
/// closed, so WebKit's processes only exist while it is on screen. Main thread only.
pub fn show_main<R: Runtime>(app: &AppHandle<R>) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
        return;
    }
    let built = tauri::WebviewWindowBuilder::new(app, "main", tauri::WebviewUrl::App("index.html".into()))
        .title("OpenVPN")
        .inner_size(400.0, 640.0)
        .min_inner_size(360.0, 580.0)
        .background_color(tauri::window::Color(0x0B, 0x0F, 0x14, 0xFF))
        .build();
    match built {
        Ok(w) => {
            let _ = w.set_focus();
        }
        Err(e) => eprintln!("window: {e}"),
    }
}

/// Destroys the window (and with it the web view) instead of hiding it.
pub fn close_main<R: Runtime>(app: &AppHandle<R>) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.destroy();
    }
}
