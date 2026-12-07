//! Profiles, proxies and settings in ~/.config/openvpn-gui/data.json.
//! Same layout the old Go app wrote, so existing data keeps working.

use serde::{Deserialize, Serialize};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
#[serde(default)]
pub struct Proxy {
    pub id: String,
    pub name: String,
    pub host: String,
    pub port: String,
    /// "", "basic" or "ntlm"
    pub auth_type: String,
    pub username: String,
    pub password: String,
}

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
#[serde(default)]
pub struct Profile {
    pub id: String,
    pub name: String,
    /// .ovpn with auth-user-pass / http-proxy removed and external files inlined
    pub ovpn_content: String,
    pub username: String,
    pub password: String,
    /// proxy picked automatically when this profile is selected ("" = none)
    pub proxy_id: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Settings {
    /// route all DNS through 1.1.1.1 / 8.8.8.8 on the tunnel, ignoring pushed servers
    pub dns_override: bool,
    pub auto_reconnect: bool,
    pub connect_on_start: bool,
    /// turn the Wi-Fi access point on when the VPN connects (and off when the user cuts it)
    pub ap_with_vpn: bool,
    /// "Por la red local": domains (with subdomains) and IPv4 ranges that skip the VPN
    pub split: Vec<String>,
    /// 10/8, 172.16/12 and 192.168/16 skip the VPN too
    pub split_private: bool,
    /// start with the session, hidden in the tray
    pub autostart: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { dns_override: true, auto_reconnect: true, connect_on_start: false, ap_with_vpn: false, split: vec![], split_private: false, autostart: true }
    }
}

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
#[serde(default)]
pub struct Data {
    pub profiles: Vec<Profile>,
    pub proxies: Vec<Proxy>,
    pub last_profile_id: String,
    pub last_proxy_id: String,
    pub settings: Settings,
    /// names the user gave to access-point clients, by MAC
    pub client_names: std::collections::HashMap<String, String>,
    /// addresses seen for each split domain, routed from the start of the next session
    pub split_known: std::collections::HashMap<String, Vec<String>>,
}

fn path() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    base.join("openvpn-gui").join("data.json")
}

impl Data {
    pub fn load() -> Data {
        match std::fs::read(path()) {
            Ok(b) => serde_json::from_slice(&b).unwrap_or_else(|e| {
                eprintln!("data.json unreadable ({e}); starting empty");
                Data::default()
            }),
            Err(_) => Data::default(),
        }
    }

    /// Atomic write (tmp + rename), mode 0600: it holds passwords.
    pub fn save(&self) -> Result<(), String> {
        let p = path();
        let dir = p.parent().unwrap();
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let tmp = dir.join("data.json.tmp");
        let body = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| e.to_string())?;
        f.write_all(&body).and_then(|_| f.sync_all()).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &p).map_err(|e| e.to_string())
    }

    pub fn profile(&self, id: &str) -> Option<&Profile> {
        self.profiles.iter().find(|p| p.id == id)
    }

    pub fn proxy(&self, id: &str) -> Option<&Proxy> {
        if id.is_empty() {
            return None;
        }
        self.proxies.iter().find(|p| p.id == id)
    }

    pub fn current_profile(&self) -> Option<&Profile> {
        self.profile(&self.last_profile_id).or(self.profiles.first())
    }
}

pub fn new_id() -> String {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    format!("{}", t.as_nanos())
}
