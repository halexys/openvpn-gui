//! Wi-Fi access point: on/off and settings through NetworkManager (`nmcli`), live state
//! and clients straight from the kernel (nl80211 over generic netlink), so polling costs
//! no process spawns and needs neither root nor `iw`. Usage is counted per client since
//! the access point was turned on.

use serde::Serialize;
use std::collections::HashMap;
use std::io;
use std::net::{Ipv4Addr, UdpSocket};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

// ---------- generic netlink / nl80211 ----------

const NLMSG_ERROR: u16 = 2;
const NLMSG_DONE: u16 = 3;
const NLM_F_REQUEST: u16 = 1;
const NLM_F_DUMP: u16 = 0x300;
const GENL_ID_CTRL: u16 = 0x10;
const CTRL_CMD_GETFAMILY: u8 = 3;
const CTRL_ATTR_FAMILY_ID: u16 = 1;
const CTRL_ATTR_FAMILY_NAME: u16 = 2;

const NL80211_CMD_GET_INTERFACE: u8 = 5;
const NL80211_CMD_GET_STATION: u8 = 17;
const NL80211_ATTR_IFINDEX: u16 = 3;
const NL80211_ATTR_IFNAME: u16 = 4;
const NL80211_ATTR_IFTYPE: u16 = 5;
const NL80211_ATTR_MAC: u16 = 6;
const NL80211_ATTR_STA_INFO: u16 = 21;
const NL80211_ATTR_SSID: u16 = 52;
const NL80211_IFTYPE_AP: u32 = 3;
const STA_INACTIVE_TIME: u16 = 1;
const STA_RX_BYTES: u16 = 2;
const STA_TX_BYTES: u16 = 3;
const STA_SIGNAL: u16 = 7;
const STA_CONNECTED_TIME: u16 = 16;
const STA_RX_BYTES64: u16 = 23;
const STA_TX_BYTES64: u16 = 24;

struct Nl {
    fd: OwnedFd,
    seq: u32,
    nl80211: u16,
}

fn attr(buf: &mut Vec<u8>, ty: u16, data: &[u8]) {
    let len = 4 + data.len();
    buf.extend_from_slice(&(len as u16).to_ne_bytes());
    buf.extend_from_slice(&ty.to_ne_bytes());
    buf.extend_from_slice(data);
    while buf.len() % 4 != 0 {
        buf.push(0);
    }
}

/// Iterates netlink attributes: (type, payload).
fn attrs(mut b: &[u8]) -> impl Iterator<Item = (u16, &[u8])> {
    std::iter::from_fn(move || {
        if b.len() < 4 {
            return None;
        }
        let len = u16::from_ne_bytes([b[0], b[1]]) as usize;
        let ty = u16::from_ne_bytes([b[2], b[3]]) & 0x3fff;
        if len < 4 || len > b.len() {
            return None;
        }
        let data = &b[4..len];
        b = &b[((len + 3) & !3).min(b.len())..];
        Some((ty, data))
    })
}

fn u32_of(d: &[u8]) -> Option<u32> {
    Some(u32::from_ne_bytes(d.get(..4)?.try_into().ok()?))
}
fn u64_of(d: &[u8]) -> Option<u64> {
    Some(u64::from_ne_bytes(d.get(..8)?.try_into().ok()?))
}

impl Nl {
    fn open() -> io::Result<Nl> {
        let fd = unsafe { libc::socket(libc::AF_NETLINK, libc::SOCK_RAW | libc::SOCK_CLOEXEC, libc::NETLINK_GENERIC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        let tv = libc::timeval { tv_sec: 1, tv_usec: 0 };
        unsafe {
            libc::setsockopt(fd.as_raw_fd(), libc::SOL_SOCKET, libc::SO_RCVTIMEO, &tv as *const _ as *const libc::c_void, std::mem::size_of::<libc::timeval>() as u32);
        }
        let mut nl = Nl { fd, seq: 1, nl80211: 0 };
        let mut a = Vec::new();
        attr(&mut a, CTRL_ATTR_FAMILY_NAME, b"nl80211\0");
        let replies = nl.request(GENL_ID_CTRL, CTRL_CMD_GETFAMILY, 0, &a)?;
        nl.nl80211 = replies
            .iter()
            .flat_map(|r| attrs(r))
            .find(|(t, _)| *t == CTRL_ATTR_FAMILY_ID)
            .and_then(|(_, d)| d.get(..2).map(|x| u16::from_ne_bytes([x[0], x[1]])))
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "nl80211 no disponible"))?;
        Ok(nl)
    }

    /// Sends one request; returns the attribute payload of every reply message.
    fn request(&mut self, family: u16, cmd: u8, flags: u16, payload: &[u8]) -> io::Result<Vec<Vec<u8>>> {
        self.seq = self.seq.wrapping_add(1);
        let len = 16 + 4 + payload.len();
        let mut m = Vec::with_capacity(len);
        m.extend_from_slice(&(len as u32).to_ne_bytes());
        m.extend_from_slice(&family.to_ne_bytes());
        m.extend_from_slice(&(NLM_F_REQUEST | flags).to_ne_bytes());
        m.extend_from_slice(&self.seq.to_ne_bytes());
        m.extend_from_slice(&0u32.to_ne_bytes());
        m.extend_from_slice(&[cmd, 1, 0, 0]);
        m.extend_from_slice(payload);
        let sent = unsafe { libc::send(self.fd.as_raw_fd(), m.as_ptr() as *const libc::c_void, m.len(), 0) };
        if sent < 0 {
            return Err(io::Error::last_os_error());
        }
        let dump = flags & NLM_F_DUMP != 0;
        let mut out = Vec::new();
        let mut buf = vec![0u8; 32768];
        loop {
            let n = unsafe { libc::recv(self.fd.as_raw_fd(), buf.as_mut_ptr() as *mut libc::c_void, buf.len(), 0) };
            if n < 0 {
                return Err(io::Error::last_os_error());
            }
            let mut b = &buf[..n as usize];
            while b.len() >= 16 {
                let mlen = u32::from_ne_bytes(b[0..4].try_into().unwrap()) as usize;
                let mty = u16::from_ne_bytes([b[4], b[5]]);
                let mseq = u32::from_ne_bytes(b[8..12].try_into().unwrap());
                if mlen < 16 || mlen > b.len() {
                    break;
                }
                if mseq == self.seq {
                    match mty {
                        NLMSG_DONE => return Ok(out),
                        NLMSG_ERROR => {
                            let code = i32::from_ne_bytes(b[16..20].try_into().unwrap_or([0; 4]));
                            if code != 0 {
                                return Err(io::Error::from_raw_os_error(-code));
                            }
                            return Ok(out);
                        }
                        _ if mlen >= 20 => {
                            out.push(b[20..mlen].to_vec());
                            if !dump {
                                return Ok(out);
                            }
                        }
                        _ => {}
                    }
                }
                b = &b[((mlen + 3) & !3).min(b.len())..];
            }
        }
    }

    /// The first interface in AP mode: (ifindex, ifname, ssid).
    fn ap_interface(&mut self) -> io::Result<Option<(u32, String, String)>> {
        let fam = self.nl80211;
        for r in self.request(fam, NL80211_CMD_GET_INTERFACE, NLM_F_DUMP, &[])? {
            let (mut idx, mut name, mut ty, mut ssid) = (None, String::new(), None, String::new());
            for (t, d) in attrs(&r) {
                match t {
                    NL80211_ATTR_IFINDEX => idx = u32_of(d),
                    NL80211_ATTR_IFNAME => name = String::from_utf8_lossy(d).trim_end_matches('\0').to_string(),
                    NL80211_ATTR_IFTYPE => ty = u32_of(d),
                    NL80211_ATTR_SSID => ssid = String::from_utf8_lossy(d).to_string(),
                    _ => {}
                }
            }
            if let (Some(i), Some(NL80211_IFTYPE_AP)) = (idx, ty) {
                return Ok(Some((i, name, ssid)));
            }
        }
        Ok(None)
    }

    fn stations(&mut self, ifindex: u32) -> io::Result<Vec<Station>> {
        let mut a = Vec::new();
        attr(&mut a, NL80211_ATTR_IFINDEX, &ifindex.to_ne_bytes());
        let fam = self.nl80211;
        let mut out = Vec::new();
        for r in self.request(fam, NL80211_CMD_GET_STATION, NLM_F_DUMP, &a)? {
            let mut s = Station::default();
            for (t, d) in attrs(&r) {
                match t {
                    NL80211_ATTR_MAC if d.len() >= 6 => {
                        s.mac = d[..6].iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(":");
                    }
                    NL80211_ATTR_STA_INFO => {
                        let (mut rx32, mut tx32, mut rx64, mut tx64) = (None, None, None, None);
                        for (st, sd) in attrs(d) {
                            match st {
                                STA_INACTIVE_TIME => s.inactive_ms = u32_of(sd).unwrap_or(0),
                                STA_RX_BYTES => rx32 = u32_of(sd),
                                STA_TX_BYTES => tx32 = u32_of(sd),
                                STA_RX_BYTES64 => rx64 = u64_of(sd),
                                STA_TX_BYTES64 => tx64 = u64_of(sd),
                                STA_SIGNAL => s.signal = sd.first().map(|b| *b as i8).unwrap_or(0),
                                STA_CONNECTED_TIME => s.connected = u32_of(sd).unwrap_or(0),
                                _ => {}
                            }
                        }
                        s.rx = rx64.or(rx32.map(u64::from)).unwrap_or(0);
                        s.tx = tx64.or(tx32.map(u64::from)).unwrap_or(0);
                    }
                    _ => {}
                }
            }
            if !s.mac.is_empty() {
                out.push(s);
            }
        }
        Ok(out)
    }
}

#[derive(Default, Debug)]
struct Station {
    mac: String,
    /// bytes the AP received from the client (its upload) / sent to it (its download)
    rx: u64,
    tx: u64,
    signal: i8,
    connected: u32,
    inactive_ms: u32,
}

// ---------- names and addresses ----------

/// MAC -> IPv4 from the kernel's ARP table for one interface.
fn arp(ifname: &str) -> HashMap<String, String> {
    let mut m = HashMap::new();
    if let Ok(s) = std::fs::read_to_string("/proc/net/arp") {
        for l in s.lines().skip(1) {
            let f: Vec<&str> = l.split_whitespace().collect();
            if f.len() >= 6 && f[5] == ifname && f[2] != "0x0" {
                m.insert(f[3].to_lowercase(), f[0].to_string());
            }
        }
    }
    m
}

/// First IPv4 address of an interface (the gateway clients see, e.g. 10.42.0.1).
fn if_ipv4(ifname: &str) -> Option<Ipv4Addr> {
    unsafe {
        let mut ifa: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut ifa) != 0 {
            return None;
        }
        let mut cur = ifa;
        let mut found = None;
        while !cur.is_null() {
            let a = &*cur;
            if !a.ifa_addr.is_null() && (*a.ifa_addr).sa_family as i32 == libc::AF_INET {
                let name = std::ffi::CStr::from_ptr(a.ifa_name).to_string_lossy();
                if name == ifname {
                    let sin = &*(a.ifa_addr as *const libc::sockaddr_in);
                    found = Some(Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr)));
                    break;
                }
            }
            cur = a.ifa_next;
        }
        libc::freeifaddrs(ifa);
        found
    }
}

pub(crate) fn dns_name(msg: &[u8], mut i: usize) -> Option<(String, usize)> {
    let mut out = String::new();
    let mut end = None;
    let mut hops = 0;
    loop {
        let len = *msg.get(i)? as usize;
        if len == 0 {
            return Some((out, end.unwrap_or(i + 1)));
        }
        if len & 0xC0 == 0xC0 {
            let ptr = ((len & 0x3F) << 8) | *msg.get(i + 1)? as usize;
            end.get_or_insert(i + 2);
            i = ptr;
            hops += 1;
            if hops > 16 {
                return None;
            }
            continue;
        }
        if !out.is_empty() {
            out.push('.');
        }
        out.push_str(&String::from_utf8_lossy(msg.get(i + 1..i + 1 + len)?));
        i += 1 + len;
    }
}

/// Reverse lookup against the access point's own DNS (NetworkManager's dnsmasq knows
/// the hostnames clients sent with DHCP).
fn ptr_lookup(server: Ipv4Addr, ip: &str) -> Option<String> {
    let parts: Vec<&str> = ip.split('.').collect();
    if parts.len() != 4 {
        return None;
    }
    let qname = format!("{}.{}.{}.{}.in-addr.arpa", parts[3], parts[2], parts[1], parts[0]);
    let id = (std::process::id() as u16) ^ (Instant::now().elapsed().subsec_nanos() as u16);
    let mut q = Vec::with_capacity(64);
    q.extend_from_slice(&id.to_be_bytes());
    q.extend_from_slice(&[0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]);
    for l in qname.split('.') {
        q.push(l.len() as u8);
        q.extend_from_slice(l.as_bytes());
    }
    q.extend_from_slice(&[0, 0, 12, 0, 1]);
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.set_read_timeout(Some(Duration::from_millis(300))).ok()?;
    sock.send_to(&q, (server, 53)).ok()?;
    let mut buf = [0u8; 512];
    let n = sock.recv(&mut buf).ok()?;
    let r = &buf[..n];
    if r.len() < 12 || r[0..2] != id.to_be_bytes() || u16::from_be_bytes([r[6], r[7]]) == 0 {
        return None;
    }
    let (_, mut i) = dns_name(r, 12)?;
    i += 4;
    let (_, j) = dns_name(r, i)?;
    let ty = u16::from_be_bytes([*r.get(j)?, *r.get(j + 1)?]);
    if ty != 12 {
        return None;
    }
    let (name, _) = dns_name(r, j + 10)?;
    let name = name.trim_end_matches('.').to_string();
    Some(name.split('.').next().unwrap_or(&name).to_string()).filter(|s| !s.is_empty())
}

// ---------- NetworkManager ----------

fn nmcli(args: &[&str]) -> Result<String, String> {
    let out = Command::new("nmcli").args(args).output().map_err(|e| format!("nmcli: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).to_string())
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if err.contains("dnsmasq") {
            "Falta dnsmasq para compartir la conexión (Arch: sudo pacman -S dnsmasq)".into()
        } else {
            err.trim_start_matches("Error: ").chars().take(160).collect()
        })
    }
}

/// Splits nmcli terse output (':' separated, '\:' escaped).
fn terse(line: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut esc = false;
    for c in line.chars() {
        match (esc, c) {
            (true, c) => {
                out.last_mut().unwrap().push(c);
                esc = false;
            }
            (false, '\\') => esc = true,
            (false, ':') => out.push(String::new()),
            (false, c) => out.last_mut().unwrap().push(c),
        }
    }
    out
}

pub fn nm_available() -> bool {
    Command::new("nmcli").arg("-v").output().map(|o| o.status.success()).unwrap_or(false)
}

fn wifi_device() -> Option<String> {
    let s = nmcli(&["-t", "-f", "DEVICE,TYPE", "dev"]).ok()?;
    s.lines().map(terse).find(|f| f.get(1).map(String::as_str) == Some("wifi")).map(|f| f[0].clone())
}

/// UUID of the saved access-point connection (prefers one called "Hotspot").
fn ap_uuid() -> Option<String> {
    let list = nmcli(&["-t", "-f", "NAME,UUID,TYPE", "con", "show"]).ok()?;
    let wifi: Vec<(String, String)> = list
        .lines()
        .map(terse)
        .filter(|f| f.get(2).map(String::as_str) == Some("802-11-wireless"))
        .map(|f| (f[0].clone(), f[1].clone()))
        .collect();
    if wifi.is_empty() {
        return None;
    }
    let mut args = vec!["-t", "-f", "connection.uuid,802-11-wireless.mode", "con", "show"];
    args.extend(wifi.iter().map(|(_, u)| u.as_str()));
    let info = nmcli(&args).ok()?;
    let mut aps = Vec::new();
    let mut cur_uuid = String::new();
    for l in info.lines() {
        let f = terse(l);
        match f.first().map(String::as_str) {
            Some("connection.uuid") => cur_uuid = f.get(1).cloned().unwrap_or_default(),
            Some("802-11-wireless.mode") if f.get(1).map(String::as_str) == Some("ap") => aps.push(cur_uuid.clone()),
            _ => {}
        }
    }
    wifi.iter().find(|(n, u)| n == "Hotspot" && aps.contains(u)).map(|(_, u)| u.clone()).or_else(|| aps.first().cloned())
}

#[derive(Serialize, Default)]
pub struct ApConfig {
    pub configured: bool,
    pub ssid: String,
    pub password: String,
    pub band: String,
}

pub fn config() -> ApConfig {
    let Some(uuid) = ap_uuid() else { return ApConfig::default() };
    let get = |field: &str, secrets: bool| {
        let mut a = vec!["-g", field];
        if secrets {
            a.insert(0, "-s");
        }
        a.extend(["con", "show", uuid.as_str()]);
        nmcli(&a).map(|s| s.trim().to_string()).unwrap_or_default()
    };
    ApConfig {
        configured: true,
        ssid: get("802-11-wireless.ssid", false),
        password: get("802-11-wireless-security.psk", true),
        band: match get("802-11-wireless.band", false).as_str() {
            "a" => "5 GHz".into(),
            "bg" => "2.4 GHz".into(),
            _ => String::new(),
        },
    }
}

/// Saves name and password; creates the access point if there is none (that also turns it on).
pub fn save_config(ssid: &str, password: &str) -> Result<(), String> {
    if ssid.trim().is_empty() || ssid.len() > 32 {
        return Err("El nombre de red debe tener entre 1 y 32 caracteres".into());
    }
    if password.len() < 8 || password.len() > 63 {
        return Err("La clave debe tener entre 8 y 63 caracteres".into());
    }
    match ap_uuid() {
        Some(uuid) => {
            nmcli(&["con", "modify", "uuid", &uuid, "802-11-wireless.ssid", ssid, "wifi-sec.key-mgmt", "wpa-psk", "wifi-sec.psk", password])?;
            if active_ifindex().is_some() {
                nmcli(&["con", "up", "uuid", &uuid])?;
            }
            Ok(())
        }
        None => {
            let dev = wifi_device().ok_or("No hay tarjeta Wi-Fi")?;
            nmcli(&["dev", "wifi", "hotspot", "ifname", &dev, "ssid", ssid, "password", password]).map(|_| ())
        }
    }
}

pub fn set_on(on: bool) -> Result<(), String> {
    let uuid = ap_uuid();
    if on {
        let uuid = uuid.ok_or("NOCONFIG")?;
        nmcli(&["con", "up", "uuid", &uuid]).map(|_| ())
    } else if let Some(uuid) = uuid {
        nmcli(&["con", "down", "uuid", &uuid]).map(|_| ())
    } else {
        Ok(())
    }
}

fn active_ifindex() -> Option<u32> {
    Nl::open().ok()?.ap_interface().ok().flatten().map(|x| x.0)
}

// ---------- live state ----------

#[derive(Serialize, Clone, Default, Debug, PartialEq)]
pub struct Client {
    pub mac: String,
    pub ip: String,
    pub host: String,
    /// bytes since the access point was turned on
    pub down: u64,
    pub up: u64,
    pub down_rate: f64,
    pub up_rate: f64,
    pub signal: i8,
    pub connected_secs: u64,
    pub online: bool,
    /// seconds since it was last seen (offline clients)
    pub gone_secs: u64,
}

#[derive(Serialize, Clone, Default, Debug, PartialEq)]
pub struct ApView {
    /// NetworkManager and a Wi-Fi card are there: the feature can be offered
    pub available: bool,
    pub active: bool,
    pub ifname: String,
    pub ssid: String,
    pub clients: Vec<Client>,
    pub down_rate: f64,
    pub up_rate: f64,
    pub down: u64,
    pub up: u64,
}

struct Track {
    base_rx: u64,
    base_tx: u64,
    last_rx: u64,
    last_tx: u64,
    last_t: Instant,
    rx_rate: f64,
    tx_rate: f64,
    signal: i8,
    connected: u64,
    online: bool,
    last_seen: Instant,
    ip: String,
    host: String,
}

pub struct Ap {
    nl: Mutex<Option<Nl>>,
    tracks: Mutex<HashMap<String, Track>>,
    was_active: Mutex<bool>,
    available: bool,
}

impl Ap {
    pub fn new() -> Ap {
        let available = nm_available() && wifi_device().is_some();
        Ap { nl: Mutex::new(Nl::open().ok()), tracks: Mutex::new(HashMap::new()), was_active: Mutex::new(false), available }
    }

    /// One poll: reads interface + stations from the kernel and updates the counters.
    pub fn poll(&self) -> ApView {
        let mut view = ApView { available: self.available, ..Default::default() };
        let mut nl = self.nl.lock().unwrap();
        if nl.is_none() {
            *nl = Nl::open().ok();
        }
        let Some(n) = nl.as_mut() else { return view };
        let iface = match n.ap_interface() {
            Ok(i) => i,
            Err(_) => {
                *nl = None; // reopen next time
                return view;
            }
        };
        let mut was = self.was_active.lock().unwrap();
        let mut tracks = self.tracks.lock().unwrap();
        let Some((idx, ifname, ssid)) = iface else {
            *was = false;
            return view;
        };
        if !*was {
            // turned on (or first seen): usage counts from here
            tracks.clear();
            *was = true;
        }
        view.active = true;
        view.ssid = ssid;
        let stations = n.stations(idx).unwrap_or_default();
        drop(nl);
        let ips = arp(&ifname);
        let gw = if_ipv4(&ifname);
        let now = Instant::now();
        for t in tracks.values_mut() {
            t.online = false;
        }
        for s in stations {
            let t = tracks.entry(s.mac.clone()).or_insert_with(|| Track {
                base_rx: 0,
                base_tx: 0,
                last_rx: s.rx,
                last_tx: s.tx,
                last_t: now,
                rx_rate: 0.0,
                tx_rate: 0.0,
                signal: 0,
                connected: 0,
                online: true,
                last_seen: now,
                ip: String::new(),
                host: String::new(),
            });
            if s.rx < t.last_rx || s.tx < t.last_tx {
                // the client reconnected: the driver restarted its counters
                t.base_rx += t.last_rx;
                t.base_tx += t.last_tx;
                t.last_rx = 0;
                t.last_tx = 0;
            }
            let dt = now.duration_since(t.last_t).as_secs_f64();
            if dt >= 0.5 {
                t.rx_rate = (s.rx - t.last_rx) as f64 / dt;
                t.tx_rate = (s.tx - t.last_tx) as f64 / dt;
                t.last_t = now;
            }
            t.last_rx = s.rx;
            t.last_tx = s.tx;
            t.signal = s.signal;
            t.connected = s.connected as u64;
            t.online = true;
            t.last_seen = now;
            if let Some(ip) = ips.get(&s.mac) {
                if *ip != t.ip {
                    t.ip = ip.clone();
                    t.host.clear();
                }
            }
            if t.host.is_empty() && !t.ip.is_empty() {
                if let Some(g) = gw {
                    t.host = ptr_lookup(g, &t.ip).unwrap_or_else(|| "-".into());
                }
            }
        }
        view.ifname = ifname;
        for (mac, t) in tracks.iter_mut() {
            if !t.online {
                t.rx_rate = 0.0;
                t.tx_rate = 0.0;
            }
            let c = Client {
                mac: mac.clone(),
                ip: t.ip.clone(),
                host: if t.host == "-" { String::new() } else { t.host.clone() },
                down: t.base_tx + t.last_tx,
                up: t.base_rx + t.last_rx,
                down_rate: t.tx_rate,
                up_rate: t.rx_rate,
                signal: t.signal,
                connected_secs: t.connected,
                online: t.online,
                gone_secs: if t.online { 0 } else { now.duration_since(t.last_seen).as_secs() },
            };
            view.down += c.down;
            view.up += c.up;
            view.down_rate += c.down_rate;
            view.up_rate += c.up_rate;
            view.clients.push(c);
        }
        view.clients.sort_by(|a, b| b.online.cmp(&a.online).then(b.down.cmp(&a.down)));
        view
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terse_split() {
        assert_eq!(terse("Mi\\:red:abc:802-11-wireless"), vec!["Mi:red", "abc", "802-11-wireless"]);
    }

    #[test]
    fn attr_roundtrip() {
        let mut b = Vec::new();
        attr(&mut b, 3, &7u32.to_ne_bytes());
        attr(&mut b, 4, b"wl0\0");
        let v: Vec<(u16, Vec<u8>)> = attrs(&b).map(|(t, d)| (t, d.to_vec())).collect();
        assert_eq!(v[0], (3, 7u32.to_ne_bytes().to_vec()));
        assert_eq!(v[1], (4, b"wl0\0".to_vec()));
    }

    /// Live check against the real kernel; prints what it sees (no assertions on data).
    #[test]
    #[ignore]
    fn live_poll() {
        let ap = Ap::new();
        let v = ap.poll();
        println!("{v:#?}");
        std::thread::sleep(Duration::from_secs(2));
        println!("{:#?}", ap.poll());
    }
}
