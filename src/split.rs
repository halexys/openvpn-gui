//! Split tunnel ("Por la red local"), root side. Lives inside the helper, so whatever it
//! changes disappears with the tunnel.
//!
//! - Ranges (and the private ranges, if enabled) get routes via the gateway of the
//!   default route that was there before the VPN (e.g. eno1).
//! - Domains are added as routing domains (`~uci.cu`) to that link in systemd-resolved,
//!   so their names are asked to the local DNS while everything else goes to the VPN's.
//!   Every address resolved answers for them (subdomains and CNAME targets included)
//!   gets a /32 route via the same gateway, learned from resolved's monitor socket.
//! - Without systemd-resolved the domains are resolved against the local DNS at start
//!   and every few minutes (no subdomains, and apps keep using the VPN's DNS).
//!
//! All routes are tagged `proto 199`, so removing them is one flush, also after a crash.

use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, UdpSocket};
use std::os::unix::net::UnixStream;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const PROTO: &str = "199";
const METRIC: &str = "1000";
const MONITOR: &str = "/run/systemd/resolve/io.systemd.Resolve.Monitor";
const RESOLVED: &str = "/run/systemd/resolve/io.systemd.Resolve";
const MAX_ROUTES: usize = 4096;
pub const PRIVATE: &[&str] = &["10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16"];

#[derive(Debug, Clone, PartialEq)]
pub enum Entry {
    Domain(String),
    Net(Ipv4Addr, u8),
}

impl Entry {
    /// Accepts `uci.cu`, `*.uci.cu`, `https://www.uci.cu/x`, `200.55.128.0/18`, `1.2.3.4`.
    pub fn parse(s: &str) -> Option<Entry> {
        let s = s.trim().to_ascii_lowercase();
        if let Some((ip, bits)) = s.split_once('/') {
            if let (Ok(ip), Ok(bits)) = (ip.parse::<Ipv4Addr>(), bits.parse::<u8>()) {
                if bits <= 32 {
                    return Some(Entry::Net(Ipv4Addr::from(u32::from(ip) & mask(bits)), bits));
                }
                return None;
            }
        }
        if let Ok(ip) = s.parse::<Ipv4Addr>() {
            return Some(Entry::Net(ip, 32));
        }
        let mut d = s.as_str();
        if let Some((_, rest)) = d.split_once("://") {
            d = rest;
        }
        d = d.split(['/', '?', '#']).next().unwrap_or("");
        d = d.rsplit('@').next().unwrap_or(d);
        d = d.split(':').next().unwrap_or(d);
        let d = d.trim_start_matches("*.").trim_matches('.');
        let ok = d.len() <= 253
            && d.contains('.')
            && d.split('.').all(|l| !l.is_empty() && l.len() <= 63 && !l.starts_with('-') && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
            && !d.rsplit('.').next().unwrap_or("").bytes().all(|b| b.is_ascii_digit());
        ok.then(|| Entry::Domain(d.to_string()))
    }

    pub fn text(&self) -> String {
        match self {
            Entry::Domain(d) => d.clone(),
            Entry::Net(ip, 32) => ip.to_string(),
            Entry::Net(ip, b) => format!("{ip}/{b}"),
        }
    }
}

fn mask(bits: u8) -> u32 {
    if bits == 0 { 0 } else { u32::MAX << (32 - bits as u32) }
}

/// The listed domain `name` falls under, if any (the most specific one).
pub fn domain_of<'a>(name: &str, domains: &'a [String]) -> Option<&'a String> {
    let name = name.trim_end_matches('.').to_ascii_lowercase();
    domains
        .iter()
        .filter(|d| name == **d || name.ends_with(&format!(".{d}")))
        .max_by_key(|d| d.len())
}

/// What the GUI sends in the helper's first line, under "split".
#[derive(Deserialize, Default, Debug)]
#[serde(default)]
pub struct Spec {
    pub entries: Vec<String>,
    pub private: bool,
    /// addresses learned in earlier sessions, routed from the start: domain -> IPs
    pub known: HashMap<String, Vec<String>>,
}

impl Spec {
    fn parts(&self) -> (Vec<String>, Vec<(Ipv4Addr, u8)>) {
        let mut domains = Vec::new();
        let mut nets = Vec::new();
        for e in self.entries.iter().filter_map(|e| Entry::parse(e)) {
            match e {
                Entry::Domain(d) if !domains.contains(&d) => domains.push(d),
                Entry::Net(ip, b) => nets.push((ip, b)),
                _ => {}
            }
        }
        if self.private {
            nets.extend(PRIVATE.iter().filter_map(|p| match Entry::parse(p) {
                Some(Entry::Net(ip, b)) => Some((ip, b)),
                _ => None,
            }));
        }
        (domains, nets)
    }
}

// ---------- system ----------

#[derive(Clone, PartialEq, Debug)]
pub struct Uplink {
    pub dev: String,
    pub gw: Option<Ipv4Addr>,
}

/// The default route that does not go into a tunnel, lowest metric first.
pub fn uplink_from(route_table: &str) -> Option<Uplink> {
    let hex = |s: &str| u32::from_str_radix(s, 16).ok().map(|v| Ipv4Addr::from(u32::from_be(v)));
    route_table
        .lines()
        .skip(1)
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            if f.len() < 8 || f[1] != "00000000" || f[7] != "00000000" {
                return None;
            }
            let dev = f[0];
            if dev.starts_with("tun") || dev.starts_with("tap") || dev.starts_with("wg") || dev == "lo" {
                return None;
            }
            let flags = u32::from_str_radix(f[3], 16).ok()?;
            if flags & 1 == 0 {
                return None; // not up
            }
            let gw = hex(f[2]).filter(|g| !g.is_unspecified());
            Some((f[6].parse::<u32>().unwrap_or(0), Uplink { dev: dev.to_string(), gw }))
        })
        .min_by_key(|(m, _)| *m)
        .map(|(_, u)| u)
}

fn uplink() -> Option<Uplink> {
    uplink_from(&std::fs::read_to_string("/proc/net/route").ok()?)
}

fn run(prog: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new(prog).args(args).output().map_err(|e| format!("{prog}: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).to_string())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

fn route_add(up: &Uplink, net: &str) -> Result<(), String> {
    let mut a = vec!["-4", "route", "add", net];
    let gw = up.gw.map(|g| g.to_string());
    if let Some(g) = gw.as_deref() {
        a.extend(["via", g]);
    }
    a.extend(["dev", &up.dev, "proto", PROTO, "metric", METRIC]);
    match run("ip", &a) {
        Err(e) if !e.contains("File exists") => Err(e),
        _ => Ok(()),
    }
}

fn routes_flush() {
    let _ = run("ip", &["-4", "route", "flush", "proto", PROTO]);
}

/// `resolvectl domain eno1` -> ["uci.cu", "~foo"]
fn link_domains(dev: &str) -> Option<Vec<String>> {
    let out = run("resolvectl", &["domain", dev]).ok()?;
    let line = out.lines().next()?;
    Some(line.split_once("):").map(|(_, r)| r).unwrap_or("").split_whitespace().map(str::to_string).collect())
}

fn set_link_domains(dev: &str, doms: &[String]) -> Result<(), String> {
    let mut a = vec!["domain", dev];
    a.extend(doms.iter().map(String::as_str));
    if doms.is_empty() {
        a.push("");
    }
    run("resolvectl", &a).map(|_| ())
}

fn link_dns(dev: &str) -> Vec<Ipv4Addr> {
    run("resolvectl", &["dns", dev])
        .ok()
        .and_then(|o| o.lines().next().map(str::to_string))
        .map(|l| l.split_once("):").map(|(_, r)| r.to_string()).unwrap_or_default())
        .unwrap_or_default()
        .split_whitespace()
        .filter_map(|s| s.split('%').next()?.split('#').next()?.parse().ok())
        .collect()
}

fn resolv_conf_dns() -> Vec<Ipv4Addr> {
    std::fs::read_to_string("/etc/resolv.conf")
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.trim().strip_prefix("nameserver"))
        .filter_map(|s| s.trim().parse::<Ipv4Addr>().ok())
        .filter(|ip| !ip.is_loopback())
        .collect()
}

/// A query for `name` straight to `server`, out of `dev` (so it never enters the tunnel).
fn query_a(server: Ipv4Addr, dev: &str, name: &str) -> Vec<Ipv4Addr> {
    let id = (std::process::id() as u16) ^ (Instant::now().elapsed().subsec_nanos() as u16) ^ 0x5a5a;
    let mut q = Vec::with_capacity(64);
    q.extend_from_slice(&id.to_be_bytes());
    q.extend_from_slice(&[0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]);
    for l in name.split('.') {
        q.push(l.len() as u8);
        q.extend_from_slice(l.as_bytes());
    }
    q.extend_from_slice(&[0, 0, 1, 0, 1]);
    let Ok(sock) = UdpSocket::bind("0.0.0.0:0") else { return vec![] };
    {
        use std::os::fd::AsRawFd;
        let d = dev.as_bytes();
        unsafe {
            libc::setsockopt(sock.as_raw_fd(), libc::SOL_SOCKET, libc::SO_BINDTODEVICE, d.as_ptr() as *const _, d.len() as u32);
        }
    }
    let _ = sock.set_read_timeout(Some(Duration::from_millis(1500)));
    if sock.send_to(&q, (server, 53)).is_err() {
        return vec![];
    }
    let mut buf = [0u8; 1500];
    let Ok(n) = sock.recv(&mut buf) else { return vec![] };
    parse_a(&buf[..n], id)
}

fn parse_a(r: &[u8], id: u16) -> Vec<Ipv4Addr> {
    let mut out = Vec::new();
    if r.len() < 12 || r[0..2] != id.to_be_bytes() {
        return out;
    }
    let an = u16::from_be_bytes([r[6], r[7]]);
    let Some((_, mut i)) = crate::ap::dns_name(r, 12) else { return out };
    i += 4;
    for _ in 0..an {
        let Some((_, j)) = crate::ap::dns_name(r, i) else { break };
        let (Some(ty), Some(len)) = (r.get(j..j + 2), r.get(j + 8..j + 10)) else { break };
        let ty = u16::from_be_bytes([ty[0], ty[1]]);
        let len = u16::from_be_bytes([len[0], len[1]]) as usize;
        if ty == 1 && len == 4 {
            if let Some(a) = r.get(j + 10..j + 14) {
                out.push(Ipv4Addr::new(a[0], a[1], a[2], a[3]));
            }
        }
        i = j + 10 + len;
    }
    out
}

/// One message of resolved's monitor: (names asked and answered, IPv4 addresses answered).
pub fn monitor_answer(v: &serde_json::Value) -> (Vec<String>, Vec<Ipv4Addr>) {
    let p = v.get("parameters").unwrap_or(v);
    let mut names = Vec::new();
    for k in ["question", "collectedQuestions"] {
        for q in p.get(k).and_then(|x| x.as_array()).into_iter().flatten() {
            if let Some(n) = q.get("name").and_then(|n| n.as_str()) {
                names.push(n.to_string());
            }
        }
    }
    let mut ips = Vec::new();
    for a in p.get("answer").and_then(|x| x.as_array()).into_iter().flatten() {
        let Some(rr) = a.get("rr") else { continue };
        if let Some(n) = rr.pointer("/key/name").and_then(|n| n.as_str()) {
            names.push(n.to_string());
        }
        // CNAME targets belong to the same answer
        if let Some(n) = rr.get("name").and_then(|n| n.as_str()) {
            names.push(n.to_string());
        }
        let is_a = rr.pointer("/key/type").and_then(|t| t.as_u64()) == Some(1);
        if let Some(b) = rr.get("address").and_then(|x| x.as_array()) {
            let b: Vec<u8> = b.iter().filter_map(|x| x.as_u64().map(|v| v as u8)).collect();
            if is_a && b.len() == 4 {
                ips.push(Ipv4Addr::new(b[0], b[1], b[2], b[3]));
            }
        }
    }
    (names, ips)
}

// ---------- runtime ----------

type Emit = Arc<dyn Fn(&str) + Send + Sync>;

struct State {
    up: Uplink,
    /// /32 routes in place, with the domain they belong to
    ips: HashMap<Ipv4Addr, String>,
    /// routing domains we added to the uplink (to take back exactly those)
    added: Vec<String>,
    done: bool,
}

pub struct Split {
    domains: Vec<String>,
    nets: Vec<(Ipv4Addr, u8)>,
    st: Mutex<State>,
    stop: AtomicBool,
    emit: Emit,
}

impl Split {
    /// Applies the spec and starts the watchers. None when there is nothing to do.
    pub fn start(spec: Spec, emit: Emit) -> Option<Arc<Split>> {
        let (domains, nets) = spec.parts();
        // whatever a killed helper left behind
        routes_flush();
        if domains.is_empty() && nets.is_empty() {
            emit("split off");
            return None;
        }
        let Some(up) = uplink() else {
            emit("split error sin ruta por defecto local");
            return None;
        };
        let resolved = std::path::Path::new(RESOLVED).exists() && run("resolvectl", &["status", "--no-pager"]).is_ok();
        let me = Arc::new(Split {
            domains,
            nets,
            st: Mutex::new(State { up: up.clone(), ips: HashMap::new(), added: vec![], done: false }),
            stop: AtomicBool::new(false),
            emit,
        });
        me.route_nets(&up);
        let dns = if resolved { link_dns(&up.dev) } else { resolv_conf_dns() };
        if resolved && !me.domains.is_empty() {
            me.ensure_domains();
        }
        let mode = if me.domains.is_empty() { "nets" } else if resolved { "resolved" } else { "basic" };
        let dns_txt = if dns.is_empty() { "-".into() } else { dns.iter().map(|d| d.to_string()).collect::<Vec<_>>().join(",") };
        (me.emit)(&format!("split on {} {} {} {}", up.dev, up.gw.map(|g| g.to_string()).unwrap_or("-".into()), dns_txt, mode));

        for (d, list) in &spec.known {
            if let Some(d) = domain_of(d, &me.domains).cloned() {
                for ip in list.iter().filter_map(|s| s.parse::<Ipv4Addr>().ok()) {
                    me.route_ip(ip, &d);
                }
            }
        }
        if !me.domains.is_empty() {
            if resolved && std::path::Path::new(MONITOR).exists() {
                let m = me.clone();
                std::thread::spawn(move || m.monitor());
            }
            let m = me.clone();
            std::thread::spawn(move || m.keeper(resolved));
        } else {
            let m = me.clone();
            std::thread::spawn(move || m.keeper(false));
        }
        Some(me)
    }

    fn route_nets(&self, up: &Uplink) {
        for (ip, b) in &self.nets {
            if let Err(e) = route_add(up, &format!("{ip}/{b}")) {
                (self.emit)(&format!("split error ruta {ip}/{b}: {e}"));
            }
        }
    }

    fn route_ip(&self, ip: Ipv4Addr, domain: &str) {
        if ip.is_loopback() || ip.is_unspecified() || ip.is_broadcast() || ip.is_multicast() {
            return;
        }
        let up = {
            let mut st = self.st.lock().unwrap();
            if st.done || st.ips.contains_key(&ip) || st.ips.len() >= MAX_ROUTES {
                return;
            }
            st.ips.insert(ip, domain.to_string());
            st.up.clone()
        };
        match route_add(&up, &format!("{ip}/32")) {
            Ok(()) => (self.emit)(&format!("split ip {domain} {ip}")),
            Err(e) => {
                self.st.lock().unwrap().ips.remove(&ip);
                (self.emit)(&format!("split error ruta {ip}: {e}"));
            }
        }
    }

    /// Our `~domain`s on the uplink, keeping whatever else NetworkManager put there.
    fn ensure_domains(&self) {
        let dev = self.st.lock().unwrap().up.dev.clone();
        let Some(cur) = link_domains(&dev) else { return };
        let have: HashSet<&str> = cur.iter().map(|d| d.trim_start_matches('~')).collect();
        let missing: Vec<String> = self.domains.iter().filter(|d| !have.contains(d.as_str())).map(|d| format!("~{d}")).collect();
        if missing.is_empty() {
            return;
        }
        let mut all = cur.clone();
        all.extend(missing.iter().cloned());
        match set_link_domains(&dev, &all) {
            Ok(()) => {
                // answers cached from the VPN's DNS would keep these names on the tunnel
                let _ = run("resolvectl", &["flush-caches"]);
                let mut st = self.st.lock().unwrap();
                for m in missing {
                    if !st.added.contains(&m) {
                        st.added.push(m);
                    }
                }
            }
            Err(e) => (self.emit)(&format!("split error dns: {e}")),
        }
    }

    fn monitor(self: Arc<Self>) {
        while !self.stop.load(Ordering::Relaxed) {
            if let Err(e) = self.monitor_once() {
                if !self.stop.load(Ordering::Relaxed) {
                    (self.emit)(&format!("split warn monitor: {e}"));
                }
            }
            std::thread::sleep(Duration::from_secs(3));
        }
    }

    fn monitor_once(&self) -> Result<(), String> {
        let mut s = UnixStream::connect(MONITOR).map_err(|e| e.to_string())?;
        s.write_all(b"{\"method\":\"io.systemd.Resolve.Monitor.SubscribeQueryResults\",\"more\":true}\0").map_err(|e| e.to_string())?;
        let mut r = BufReader::new(s);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            if r.read_until(0, &mut buf).map_err(|e| e.to_string())? == 0 || self.stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            if buf.last() == Some(&0) {
                buf.pop();
            }
            let Ok(v) = serde_json::from_slice::<serde_json::Value>(&buf) else { continue };
            if let Some(err) = v.get("error").and_then(|e| e.as_str()) {
                return Err(err.to_string());
            }
            let (names, ips) = monitor_answer(&v);
            if ips.is_empty() {
                continue;
            }
            if let Some(d) = names.iter().find_map(|n| domain_of(n, &self.domains)).cloned() {
                for ip in ips {
                    self.route_ip(ip, &d);
                }
            }
        }
    }

    /// Follows uplink changes (cable -> Wi-Fi), puts our routing domains back if
    /// something rewrote them, and in basic mode re-resolves the domains.
    fn keeper(self: Arc<Self>, resolved: bool) {
        let mut last_resolve: Option<Instant> = None;
        while !self.stop.load(Ordering::Relaxed) {
            if let Some(now) = uplink() {
                let changed = {
                    let mut st = self.st.lock().unwrap();
                    if st.done {
                        return;
                    }
                    (st.up != now).then(|| std::mem::replace(&mut st.up, now.clone()))
                };
                if let Some(old) = changed {
                    if resolved {
                        self.restore_domains(&old.dev);
                    }
                    routes_flush();
                    self.route_nets(&now);
                    let ips: Vec<Ipv4Addr> = self.st.lock().unwrap().ips.keys().copied().collect();
                    for ip in ips {
                        let _ = route_add(&now, &format!("{ip}/32"));
                    }
                    let dns = if resolved { link_dns(&now.dev) } else { resolv_conf_dns() };
                    (self.emit)(&format!(
                        "split on {} {} {} {}",
                        now.dev,
                        now.gw.map(|g| g.to_string()).unwrap_or("-".into()),
                        if dns.is_empty() { "-".into() } else { dns.iter().map(|d| d.to_string()).collect::<Vec<_>>().join(",") },
                        if self.domains.is_empty() { "nets" } else if resolved { "resolved" } else { "basic" }
                    ));
                }
            }
            if !self.domains.is_empty() {
                if resolved {
                    self.ensure_domains();
                }
                if !resolved && last_resolve.map_or(true, |t| t.elapsed() > Duration::from_secs(300)) {
                    last_resolve = Some(Instant::now());
                    let dev = self.st.lock().unwrap().up.dev.clone();
                    let dns = resolv_conf_dns();
                    for d in &self.domains {
                        for name in [d.clone(), format!("www.{d}")] {
                            if let Some(server) = dns.first() {
                                for ip in query_a(*server, &dev, &name) {
                                    self.route_ip(ip, d);
                                }
                            }
                        }
                    }
                }
            }
            for _ in 0..20 {
                if self.stop.load(Ordering::Relaxed) {
                    return;
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        }
    }

    fn restore_domains(&self, dev: &str) {
        let added = std::mem::take(&mut self.st.lock().unwrap().added);
        if added.is_empty() {
            return;
        }
        if let Some(cur) = link_domains(dev) {
            let keep: Vec<String> = cur.into_iter().filter(|d| !added.contains(d)).collect();
            let _ = set_link_domains(dev, &keep);
            let _ = run("resolvectl", &["flush-caches"]);
        }
    }

    /// Undo everything. Safe to call more than once and from any thread.
    pub fn cleanup(&self) {
        self.stop.store(true, Ordering::Relaxed);
        let dev = {
            let mut st = self.st.lock().unwrap();
            if st.done {
                return;
            }
            st.done = true;
            st.up.dev.clone()
        };
        self.restore_domains(&dev);
        routes_flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries() {
        assert_eq!(Entry::parse("UCI.cu"), Some(Entry::Domain("uci.cu".into())));
        assert_eq!(Entry::parse("*.uci.cu."), Some(Entry::Domain("uci.cu".into())));
        assert_eq!(Entry::parse("https://intranet.uci.cu:8443/a?b"), Some(Entry::Domain("intranet.uci.cu".into())));
        assert_eq!(Entry::parse("200.55.130.7/18"), Some(Entry::Net("200.55.128.0".parse().unwrap(), 18)));
        assert_eq!(Entry::parse("10.0.0.4"), Some(Entry::Net("10.0.0.4".parse().unwrap(), 32)));
        assert_eq!(Entry::parse("1.2.3.4/33"), None);
        assert_eq!(Entry::parse("uci"), None);
        assert_eq!(Entry::parse("a b.cu"), None);
        assert_eq!(Entry::parse("uci.cu; rm -rf"), None);
        assert_eq!(Entry::parse("-x.cu"), None);
        assert_eq!(Entry::parse("1.2.3"), None);
    }

    #[test]
    fn domain_match() {
        let d = vec!["uci.cu".to_string(), "mail.uci.cu".to_string()];
        assert_eq!(domain_of("UCI.cu.", &d).map(String::as_str), Some("uci.cu"));
        assert_eq!(domain_of("x.mail.uci.cu", &d).map(String::as_str), Some("mail.uci.cu"));
        assert_eq!(domain_of("notuci.cu", &d), None);
    }

    #[test]
    fn uplink_skips_tunnel() {
        let t = "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\tMTU\tWindow\tIRTT\n\
tun0\t00000000\t0100080A\t0003\t0\t0\t0\t00000080\t0\t0\t0\n\
eno1\t00000000\tFE2C080A\t0003\t0\t0\t20100\t00000000\t0\t0\t0\n\
wlan0\t00000000\t0101A8C0\t0003\t0\t0\t20600\t00000000\t0\t0\t0\n\
tun0\t00000000\t00000000\t0001\t0\t0\t0\t00000000\t0\t0\t0\n";
        let u = uplink_from(t).unwrap();
        assert_eq!(u.dev, "eno1");
        assert_eq!(u.gw, Some("10.8.44.254".parse().unwrap()));
    }

    #[test]
    fn monitor_message() {
        let v: serde_json::Value = serde_json::from_str(
            r#"{"parameters":{"state":"success","question":[{"class":1,"type":1,"name":"www.uci.cu"}],
            "answer":[{"ifindex":2,"rr":{"key":{"class":1,"type":5,"name":"www.uci.cu"},"name":"web.uci.cu"},"raw":""},
                      {"ifindex":2,"rr":{"key":{"class":1,"type":1,"name":"web.uci.cu"},"address":[10,0,1,14]},"raw":""}]},
            "continues":true}"#,
        )
        .unwrap();
        let (names, ips) = monitor_answer(&v);
        assert!(names.contains(&"www.uci.cu".to_string()));
        assert_eq!(ips, vec!["10.0.1.14".parse::<Ipv4Addr>().unwrap()]);
        let d = vec!["uci.cu".to_string()];
        assert!(names.iter().any(|n| domain_of(n, &d).is_some()));
    }

    #[test]
    fn spec_parts() {
        let s = Spec { entries: vec!["uci.cu".into(), "uci.cu".into(), "200.55.128.0/18".into(), "bad name".into()], private: true, known: HashMap::new() };
        let (d, n) = s.parts();
        assert_eq!(d, vec!["uci.cu".to_string()]);
        assert_eq!(n.len(), 4);
    }

    #[test]
    fn a_answer() {
        // id 0x1234, 1 question uci.cu A, 1 answer pointer to name, A 10.0.0.4
        let mut r = vec![0x12, 0x34, 0x81, 0x80, 0, 1, 0, 1, 0, 0, 0, 0];
        r.extend([3, b'u', b'c', b'i', 2, b'c', b'u', 0, 0, 1, 0, 1]);
        r.extend([0xC0, 12, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 10, 0, 0, 4]);
        assert_eq!(parse_a(&r, 0x1234), vec!["10.0.0.4".parse::<Ipv4Addr>().unwrap()]);
        assert!(parse_a(&r, 0x9999).is_empty());
    }
}
