//! `pkexec openvpn-gui --setup`: install the binary root-owned in /usr/local/bin and a
//! polkit rule so that the helper starts without a password for the active session.
//! The binary must be root-owned: polkit runs it as root without asking, so a copy the
//! user could overwrite would be a free root shell.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

pub const INSTALLED: &str = "/usr/local/bin/openvpn-gui";
pub const POLICY: &str = "/usr/share/polkit-1/actions/dev.halexys.openvpn-gui.policy";
/// left behind by the old Go version
const OLD: &[&str] = &["/usr/share/polkit-1/actions/com.openvpn-gui.policy", "/etc/sudoers.d/openvpn-gui"];

fn policy() -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE policyconfig PUBLIC "-//freedesktop//DTD PolicyKit Policy Configuration 1.0//EN"
  "http://www.freedesktop.org/standards/PolicyKit/1/policyconfig.dtd">
<policyconfig>
  <vendor>openvpn-gui</vendor>
  <action id="dev.halexys.openvpn-gui.helper">
    <description>Start or stop an OpenVPN tunnel</description>
    <message>OpenVPN GUI necesita permisos para levantar el túnel</message>
    <defaults>
      <allow_any>auth_admin</allow_any>
      <allow_inactive>auth_admin</allow_inactive>
      <allow_active>yes</allow_active>
    </defaults>
    <annotate key="org.freedesktop.policykit.exec.path">{INSTALLED}</annotate>
  </action>
</policyconfig>
"#
    )
}

pub fn run() -> Result<(), String> {
    if unsafe { libc::geteuid() } != 0 {
        return Err("--setup must run as root".into());
    }
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    if me != Path::new(INSTALLED) {
        let tmp = format!("{INSTALLED}.new");
        fs::copy(&me, &tmp).map_err(|e| format!("copy: {e}"))?;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
        // fs::copy keeps the caller-independent owner (root, we are root)
        fs::rename(&tmp, INSTALLED).map_err(|e| format!("install: {e}"))?;
    }
    fs::write(POLICY, policy()).map_err(|e| format!("{POLICY}: {e}"))?;
    let _ = fs::set_permissions(POLICY, fs::Permissions::from_mode(0o644));
    for f in OLD {
        let _ = fs::remove_file(f);
    }
    Ok(())
}

/// The helper binary to hand to pkexec: the installed one (no password) if present.
pub fn helper_exe() -> std::path::PathBuf {
    if installed() {
        INSTALLED.into()
    } else {
        std::env::current_exe().unwrap_or_else(|_| INSTALLED.into())
    }
}

pub fn installed() -> bool {
    Path::new(INSTALLED).exists() && Path::new(POLICY).exists()
}

/// True when the running binary differs from the installed copy (user downloaded a new build).
pub fn outdated() -> bool {
    let Ok(me) = std::env::current_exe() else { return false };
    if me == Path::new(INSTALLED) || !installed() {
        return false;
    }
    match (fs::metadata(&me), fs::metadata(INSTALLED)) {
        (Ok(a), Ok(b)) => a.len() != b.len() || fs::read(&me).ok() != fs::read(INSTALLED).ok(),
        _ => false,
    }
}

const ICON_PNG: &[u8] = include_bytes!("../icons/icon.png");

/// Menu entry and its icon for the user (no root needed). Rewritten on every start
/// while installed, so updates of the binary refresh them.
pub fn write_desktop_entry(autostart: bool) {
    let Some(home) = std::env::var_os("HOME") else { return };
    let icons = Path::new(&home).join(".local/share/icons/hicolor/256x256/apps");
    let _ = fs::create_dir_all(&icons);
    let icon = icons.join("openvpn-gui.png");
    if fs::read(&icon).ok().as_deref() != Some(ICON_PNG) {
        let _ = fs::write(&icon, ICON_PNG);
    }
    let dir = Path::new(&home).join(".local/share/applications");
    let _ = fs::create_dir_all(&dir);
    let _ = fs::write(
        dir.join("openvpn-gui.desktop"),
        format!(
            // absolute path: GNOME Shell caches theme lookups by name and would keep an old icon
            "[Desktop Entry]\nType=Application\nName=OpenVPN GUI\nComment=Túnel OpenVPN con proxy\nExec={INSTALLED}\nIcon={}\nTerminal=false\nCategories=Network;\nStartupWMClass=openvpn-gui\n",
            icon.display()
        ),
    );
    set_autostart(autostart);
}

/// Start with the session, hidden in the tray (it never connects by itself unless the
/// user turns on "conectar al abrir"). Off removes the entry.
pub fn set_autostart(on: bool) {
    let Some(home) = std::env::var_os("HOME") else { return };
    let auto = Path::new(&home).join(".config/autostart");
    let file = auto.join("openvpn-gui.desktop");
    if !on {
        let _ = fs::remove_file(&file);
        return;
    }
    let icon = Path::new(&home).join(".local/share/icons/hicolor/256x256/apps/openvpn-gui.png");
    let _ = fs::create_dir_all(&auto);
    let _ = fs::write(
        &file,
        format!(
            "[Desktop Entry]\nType=Application\nName=OpenVPN GUI\nExec={INSTALLED} --tray\nIcon={}\nTerminal=false\nX-GNOME-Autostart-enabled=true\n",
            icon.display()
        ),
    );
}
