//! GUI side of a tunnel: starts the root helper through pkexec, speaks the management
//! protocol through it, and keeps one small state snapshot the UI and tray render.
//!
//! Everything here is non-blocking for the UI: commands only write to a pipe, and the
//! reader thread reports back through `notify`. Generations (`gen`) make late lines from
//! an old session harmless.

use crate::ovpn;
use crate::setup;
use crate::store::{Profile, Proxy, Settings};
use serde::Serialize;
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const LOG_MAX: usize = 500;

#[derive(Serialize, Clone, Default, PartialEq, Debug)]
pub struct Snapshot {
    /// idle | connecting | connected | reconnecting | disconnecting | error
    pub phase: &'static str,
    pub detail: String,
    pub error: String,
    /// unix ms when CONNECTED was reached (0 = not connected)
    pub since: u64,
    pub ip: String,
    pub remote: String,
    pub rx: u64,
    pub tx: u64,
    pub rx_rate: f64,
    pub tx_rate: f64,
    pub profile_id: String,
    pub proxy_id: String,
    pub split: SplitView,
}

/// What the helper reports about the split tunnel of this session.
#[derive(Serialize, Clone, Default, PartialEq, Debug)]
pub struct SplitView {
    /// "" (off), "resolved", "basic" (no systemd-resolved) or "nets" (only ranges)
    pub mode: String,
    pub dev: String,
    pub gw: String,
    pub dns: String,
    /// addresses routed for each domain right now
    pub per: std::collections::BTreeMap<String, u32>,
    pub ips: u32,
    pub error: String,
}

#[derive(Clone)]
pub struct Request {
    pub profile: Profile,
    pub proxy: Option<Proxy>,
    pub settings: Settings,
    pub split_known: std::collections::HashMap<String, Vec<String>>,
}

impl Request {
    pub fn split_spec(&self) -> serde_json::Value {
        split_spec(&self.settings, &self.split_known)
    }
}

pub fn split_spec(s: &Settings, known: &std::collections::HashMap<String, Vec<String>>) -> serde_json::Value {
    serde_json::json!({ "entries": s.split, "private": s.split_private, "known": known })
}

pub enum Notice {
    State(Snapshot),
    Log(String),
    /// a split domain resolved to a new address: (domain, ip)
    SplitIp(String, String),
}

struct Session {
    stdin: Option<ChildStdin>,
    openvpn_pid: Option<i32>,
    /// the helper said something: a pkexec failure after that is not "permission denied"
    helper_spoke: bool,
}

struct Inner {
    snap: Snapshot,
    session: Option<Session>,
    gen: u64,
    /// what the user wants up; None = down
    want: Option<Request>,
    /// restart with `want` as soon as the current session ends (profile/proxy switch)
    pending: bool,
    /// credentials were rejected: retrying would only repeat it
    no_retry: bool,
    retries: u32,
    last_bytes: Option<(Instant, u64, u64)>,
    /// last status line the HTTP proxy answered in this session: (code, "407 Proxy Authentication Required")
    proxy_status: Option<(u16, String)>,
    log: VecDeque<String>,
}

pub struct Vpn {
    inner: Mutex<Inner>,
    notify: Box<dyn Fn(Notice) + Send + Sync>,
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn state_label(s: &str) -> &'static str {
    match s {
        "RESOLVE" => "resolviendo",
        "TCP_CONNECT" => "conectando",
        "WAIT" => "esperando al servidor",
        "AUTH" => "autenticando",
        "GET_CONFIG" => "recibiendo configuración",
        "ASSIGN_IP" => "asignando IP",
        "ADD_ROUTES" => "añadiendo rutas",
        "AUTH_PENDING" => "autenticación pendiente",
        _ => "conectando",
    }
}

/// Turns openvpn output into a short error for the UI, when it is one.
fn classify(line: &str) -> Option<String> {
    if line.contains("AUTH_FAILED") {
        return Some("Usuario o clave del VPN rechazados".into());
    }
    if line.contains("Cannot resolve host address") || line.contains("RESOLVE: Cannot resolve") {
        return Some("No se resuelve el servidor".into());
    }
    if line.starts_with("Options error:") {
        return Some(line.chars().take(90).collect());
    }
    if line.contains("Connection refused") {
        return Some("Conexión rechazada".into());
    }
    if line.contains("Network is unreachable") {
        return Some("Red inalcanzable".into());
    }
    None
}

/// "HTTP proxy returned: 'HTTP/1.1 407 Proxy Authentication Required'" -> (407, "407 Proxy …")
fn proxy_status(line: &str) -> Option<(u16, String)> {
    let rest = line.split("HTTP proxy returned: ").nth(1)?.trim().trim_matches('\'');
    let mut it = rest.splitn(2, ' ');
    if !it.next()?.starts_with("HTTP/") {
        return None;
    }
    let tail = it.next()?.trim();
    let code = tail.split(' ').next()?.parse::<u16>().ok()?;
    Some((code, tail.chars().take(50).collect()))
}

/// openvpn gave up on the proxy: the error to show, using the last status it answered.
fn proxy_failure(line: &str, last: Option<&(u16, String)>) -> Option<String> {
    let auth_problem = line.starts_with("HTTP proxy: ") || line.contains("Proxy-Authorization phase 3 failed");
    if !(line.contains("HTTP proxy error") || auth_problem) {
        return None;
    }
    Some(match last {
        Some((407, _)) => "Proxy: 407, usuario o clave rechazados".into(),
        Some((_, text)) => format!("Proxy: {text}"),
        None if auth_problem => format!("Proxy: {}", line.trim_start_matches("HTTP proxy: ").chars().take(60).collect::<String>()),
        None => "Proxy: error".into(),
    })
}

impl Vpn {
    pub fn new(notify: impl Fn(Notice) + Send + Sync + 'static) -> Arc<Vpn> {
        Arc::new(Vpn {
            inner: Mutex::new(Inner {
                snap: Snapshot { phase: "idle", ..Default::default() },
                session: None,
                gen: 0,
                want: None,
                pending: false,
                no_retry: false,
                retries: 0,
                last_bytes: None,
                proxy_status: None,
                log: VecDeque::with_capacity(LOG_MAX),
            }),
            notify: Box::new(notify),
        })
    }

    pub fn snapshot(&self) -> Snapshot {
        self.inner.lock().unwrap().snap.clone()
    }

    pub fn log(&self) -> Vec<String> {
        self.inner.lock().unwrap().log.iter().cloned().collect()
    }

    pub fn busy(&self) -> bool {
        let i = self.inner.lock().unwrap();
        i.session.is_some() || i.want.is_some()
    }

    fn dispatch(&self, n: Vec<Notice>) {
        for x in n {
            (self.notify)(x);
        }
    }

    // ---------- commands ----------

    pub fn connect(self: &Arc<Self>, req: Request) {
        let mut n = Vec::new();
        {
            let mut i = self.inner.lock().unwrap();
            i.want = Some(req);
            i.no_retry = false;
            i.retries = 0;
            i.snap.error.clear();
            if i.session.is_some() {
                i.pending = true;
                Self::stop_session(&mut i);
                i.snap.phase = "connecting";
                i.snap.detail = "cambiando".into();
                n.push(Notice::State(i.snap.clone()));
            } else {
                self.start(&mut i, &mut n);
            }
        }
        self.dispatch(n);
    }

    pub fn disconnect(&self) {
        let mut n = Vec::new();
        {
            let mut i = self.inner.lock().unwrap();
            i.want = None;
            i.pending = false;
            if i.session.is_some() {
                Self::stop_session(&mut i);
                i.snap.phase = "disconnecting";
                i.snap.detail.clear();
            } else {
                // cancels a scheduled reconnect
                i.gen += 1;
                i.snap = Snapshot { phase: "idle", ..Default::default() };
            }
            n.push(Notice::State(i.snap.clone()));
        }
        self.dispatch(n);
    }

    /// Stop and wait (bounded) so openvpn can undo routes and DNS before we exit.
    /// Even if we don't wait, the helper notices the closed pipe and cleans up.
    pub fn shutdown(&self, timeout: Duration) {
        self.disconnect();
        let t = Instant::now();
        while t.elapsed() < timeout && self.inner.lock().unwrap().session.is_some() {
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Other openvpn processes on the machine (not ours), e.g. left by the old app.
    pub fn others(&self) -> Vec<i32> {
        let mine = self.inner.lock().unwrap().session.as_ref().and_then(|s| s.openvpn_pid);
        let Ok(rd) = std::fs::read_dir("/proc") else { return vec![] };
        rd.flatten()
            .filter_map(|e| e.file_name().to_str()?.parse::<i32>().ok())
            .filter(|pid| Some(*pid) != mine)
            .filter(|pid| std::fs::read_to_string(format!("/proc/{pid}/comm")).map(|c| c.trim() == "openvpn").unwrap_or(false))
            .collect()
    }

    // ---------- session lifecycle ----------

    fn stop_session(i: &mut Inner) {
        if let Some(s) = i.session.as_mut() {
            if let Some(mut w) = s.stdin.take() {
                let _ = w.write_all(b"signal SIGTERM\n");
                // dropping the pipe is the lifeline cut: the helper finishes the job
            }
        }
    }

    fn push_log(i: &mut Inner, n: &mut Vec<Notice>, line: String) {
        if i.log.len() >= LOG_MAX {
            i.log.pop_front();
        }
        i.log.push_back(line.clone());
        n.push(Notice::Log(line));
    }

    fn start(self: &Arc<Self>, i: &mut Inner, n: &mut Vec<Notice>) {
        let Some(req) = i.want.clone() else { return };
        i.gen += 1;
        let gen = i.gen;
        i.last_bytes = None;
        i.proxy_status = None;
        i.snap = Snapshot {
            phase: "connecting",
            detail: "pidiendo permisos".into(),
            profile_id: req.profile.id.clone(),
            proxy_id: req.proxy.as_ref().map(|p| p.id.clone()).unwrap_or_default(),
            ..Default::default()
        };
        let cfg = ovpn::build(&req.profile, req.proxy.as_ref(), &req.settings);
        let exe = setup::helper_exe();
        let spawned = Command::new("pkexec")
            .arg(&exe)
            .arg("--helper")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        let mut child = match spawned {
            Ok(c) => c,
            Err(e) => {
                i.want = None;
                i.snap = Snapshot { phase: "error", error: format!("pkexec: {e}"), ..Default::default() };
                n.push(Notice::State(i.snap.clone()));
                return;
            }
        };
        let mut stdin = child.stdin.take();
        let first = serde_json::json!({ "config": cfg, "split": req.split_spec() }).to_string();
        if let Some(w) = stdin.as_mut() {
            let _ = w.write_all(first.as_bytes());
            let _ = w.write_all(b"\n");
        }
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        i.session = Some(Session { stdin, openvpn_pid: None, helper_spoke: false });
        Self::push_log(i, n, format!("── {} {}", req.profile.name, req.proxy.as_ref().map(|p| format!("vía {}", p.name)).unwrap_or_default()));
        n.push(Notice::State(i.snap.clone()));

        let me = self.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if !line.trim().is_empty() {
                    me.on_line(gen, &format!("O pkexec: {line}"));
                }
            }
        });
        let me = self.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                me.on_line(gen, &line);
            }
            let code = child.wait().ok().and_then(|s| s.code()).unwrap_or(-1);
            me.on_end(gen, code);
        });
    }

    fn send(i: &mut Inner, cmd: &str) {
        if let Some(w) = i.session.as_mut().and_then(|s| s.stdin.as_mut()) {
            let _ = w.write_all(cmd.as_bytes());
        }
    }

    fn on_line(self: &Arc<Self>, gen: u64, line: &str) {
        let mut n = Vec::new();
        {
            let mut i = self.inner.lock().unwrap();
            if gen != i.gen {
                return;
            }
            let (kind, body) = line.split_once(' ').unwrap_or((line, ""));
            if let Some(s) = i.session.as_mut() {
                if kind == "H" || kind == "M" {
                    s.helper_spoke = true;
                }
            }
            match kind {
                "H" => self.on_helper(&mut i, &mut n, body),
                "M" => self.on_mgmt(&mut i, &mut n, body),
                _ => {
                    Self::push_log(&mut i, &mut n, body.to_string());
                    if let Some(st) = proxy_status(body) {
                        i.proxy_status = Some(st);
                    } else if let Some(e) = proxy_failure(body, i.proxy_status.as_ref()) {
                        i.snap.error = e;
                        // a proxy that answers 3xx/4xx will answer the same next time: stop
                        // instead of letting openvpn (and then us) retry forever. 5xx is the
                        // proxy's own trouble and may pass, so openvpn keeps retrying.
                        if !i.proxy_status.as_ref().is_some_and(|(c, _)| (500..600).contains(c)) {
                            i.no_retry = true;
                            Self::send(&mut i, "signal SIGTERM\n");
                            Self::push_log(&mut i, &mut n, "── el proxy rechazó la conexión: no se reintenta".into());
                        }
                        n.push(Notice::State(i.snap.clone()));
                    } else if let Some(e) = classify(body) {
                        if body.contains("AUTH_FAILED") {
                            // the VPN server rejected the credentials: same answer every time
                            i.no_retry = true;
                        }
                        i.snap.error = e;
                        n.push(Notice::State(i.snap.clone()));
                    }
                }
            }
        }
        self.dispatch(n);
    }

    fn on_helper(&self, i: &mut Inner, n: &mut Vec<Notice>, body: &str) {
        let (word, rest) = body.split_once(' ').unwrap_or((body, ""));
        match word {
            "pid" => {
                if let Some(s) = i.session.as_mut() {
                    s.openvpn_pid = rest.parse().ok();
                }
            }
            "ready" => {
                i.snap.detail = "iniciando".into();
                Self::send(i, "state on\nbytecount 1\nhold release\n");
                n.push(Notice::State(i.snap.clone()));
            }
            "error" => {
                i.snap.error = rest.to_string();
                Self::push_log(i, n, format!("helper: {rest}"));
            }
            "dropped" => Self::push_log(i, n, format!("ignoradas en el .ovpn por seguridad: {rest}")),
            "exit" => Self::push_log(i, n, format!("openvpn terminó ({rest})")),
            "split" => Self::on_split(i, n, rest),
            _ => {}
        }
    }

    fn on_split(i: &mut Inner, n: &mut Vec<Notice>, rest: &str) {
        let (word, rest) = rest.split_once(' ').unwrap_or((rest, ""));
        let v = &mut i.snap.split;
        match word {
            "on" => {
                let f: Vec<&str> = rest.split(' ').collect();
                let get = |k: usize| f.get(k).copied().filter(|x| *x != "-").unwrap_or("").to_string();
                let error = std::mem::take(&mut v.error);
                *v = SplitView { dev: get(0), gw: get(1), dns: get(2).replace(',', " "), mode: get(3), error, ..Default::default() };
                let msg = format!("── red local: {} vía {} · DNS {}", v.dev, v.gw, v.dns);
                Self::push_log(i, n, msg);
            }
            "off" => *v = SplitView::default(),
            "ip" => {
                if let Some((dom, ip)) = rest.split_once(' ') {
                    *v.per.entry(dom.to_string()).or_default() += 1;
                    v.ips += 1;
                    n.push(Notice::SplitIp(dom.to_string(), ip.to_string()));
                    Self::push_log(i, n, format!("red local: {dom} → {ip}"));
                }
            }
            "error" | "warn" => {
                if word == "error" {
                    v.error = rest.chars().take(80).collect();
                }
                Self::push_log(i, n, format!("red local: {rest}"));
            }
            _ => {}
        }
        n.push(Notice::State(i.snap.clone()));
    }

    /// New split list while a session is up: the helper re-applies it right away.
    pub fn update_split(&self, spec: serde_json::Value) {
        let mut i = self.inner.lock().unwrap();
        if let Some(w) = i.want.as_mut() {
            if let Some(e) = spec.get("entries").and_then(|e| serde_json::from_value(e.clone()).ok()) {
                w.settings.split = e;
            }
            w.settings.split_private = spec.get("private").and_then(|p| p.as_bool()).unwrap_or(false);
        }
        Self::send(&mut i, &format!("#split {spec}\n"));
    }

    fn on_mgmt(&self, i: &mut Inner, n: &mut Vec<Notice>, body: &str) {
        if let Some(s) = body.strip_prefix(">STATE:") {
            let f: Vec<&str> = s.split(',').collect();
            let name = f.get(1).copied().unwrap_or("");
            let desc = f.get(2).copied().unwrap_or("");
            match name {
                "CONNECTED" => {
                    i.snap.phase = "connected";
                    i.snap.detail.clear();
                    i.snap.error.clear();
                    i.snap.since = now_ms();
                    i.snap.ip = f.get(3).unwrap_or(&"").to_string();
                    i.snap.remote = f.get(4).unwrap_or(&"").to_string();
                    i.retries = 0;
                    if desc != "SUCCESS" {
                        i.snap.error = format!("conectado con avisos: {desc}");
                    }
                }
                "RECONNECTING" => {
                    i.snap.phase = "reconnecting";
                    i.snap.detail = desc.to_string();
                    i.snap.since = 0;
                }
                "EXITING" => {
                    if i.snap.phase != "error" {
                        i.snap.phase = "disconnecting";
                    }
                    i.snap.detail = desc.to_string();
                }
                other => {
                    if i.snap.phase != "reconnecting" {
                        i.snap.phase = "connecting";
                    }
                    i.snap.detail = state_label(other).into();
                }
            }
            Self::push_log(i, n, format!("estado: {name} {desc}"));
            n.push(Notice::State(i.snap.clone()));
        } else if let Some(s) = body.strip_prefix(">BYTECOUNT:") {
            let mut it = s.split(',').map(|x| x.trim().parse::<u64>().unwrap_or(0));
            let (rx, tx) = (it.next().unwrap_or(0), it.next().unwrap_or(0));
            let now = Instant::now();
            if let Some((t, rx0, tx0)) = i.last_bytes {
                let dt = now.duration_since(t).as_secs_f64().max(0.2);
                i.snap.rx_rate = rx.saturating_sub(rx0) as f64 / dt;
                i.snap.tx_rate = tx.saturating_sub(tx0) as f64 / dt;
            }
            i.last_bytes = Some((now, rx, tx));
            i.snap.rx = rx;
            i.snap.tx = tx;
            n.push(Notice::State(i.snap.clone()));
        } else if let Some(s) = body.strip_prefix(">PASSWORD:") {
            let req = i.want.clone();
            if s.starts_with("Need 'Auth'") {
                if let Some(r) = req {
                    let cmd = format!(
                        "username \"Auth\" {}\npassword \"Auth\" {}\n",
                        ovpn::mgmt_quote(&r.profile.username),
                        ovpn::mgmt_quote(&r.profile.password)
                    );
                    Self::send(i, &cmd);
                }
            } else if s.starts_with("Need 'HTTP Proxy'") {
                if let Some(p) = req.and_then(|r| r.proxy) {
                    let cmd = format!(
                        "username \"HTTP Proxy\" {}\npassword \"HTTP Proxy\" {}\n",
                        ovpn::mgmt_quote(&p.username),
                        ovpn::mgmt_quote(&p.password)
                    );
                    Self::send(i, &cmd);
                }
            } else if s.starts_with("Need 'Private Key'") {
                i.snap.error = "La clave privada tiene contraseña (no soportado)".into();
                i.no_retry = true;
                Self::send(i, "signal SIGTERM\n");
            } else if s.starts_with("Verification Failed: 'HTTP Proxy'") {
                i.snap.error = "Proxy: usuario o clave rechazados".into();
                i.no_retry = true;
            } else if s.starts_with("Verification Failed") {
                i.snap.error = "Usuario o clave del VPN rechazados".into();
                i.no_retry = true;
            }
            Self::push_log(i, n, format!("mgmt: PASSWORD {}", s.split(" SC:").next().unwrap_or(s)));
            n.push(Notice::State(i.snap.clone()));
        } else if let Some(s) = body.strip_prefix(">FATAL:") {
            i.snap.error = s.to_string();
            Self::push_log(i, n, format!("FATAL: {s}"));
        } else if body.starts_with(">HOLD:") {
            Self::send(i, "hold release\n");
        } else if body.starts_with("ERROR:") {
            Self::push_log(i, n, format!("mgmt: {body}"));
        }
    }

    fn on_end(self: &Arc<Self>, gen: u64, code: i32) {
        let mut n = Vec::new();
        {
            let mut i = self.inner.lock().unwrap();
            if gen != i.gen {
                return;
            }
            let spoke = i.session.as_ref().map(|s| s.helper_spoke).unwrap_or(false);
            i.session = None;
            i.last_bytes = None;
            i.snap.rx_rate = 0.0;
            i.snap.tx_rate = 0.0;
            i.snap.since = 0;
            if !spoke && (code == 126 || code == 127) {
                // pkexec: dialog dismissed (126) or not authorized (127)
                i.want = None;
                i.pending = false;
                i.snap = Snapshot { phase: "error", error: "Permiso denegado".into(), ..Default::default() };
                n.push(Notice::State(i.snap.clone()));
            } else if i.pending && i.want.is_some() {
                i.pending = false;
                self.start(&mut i, &mut n);
            } else if let Some(req) = i.want.clone().filter(|r| r.settings.auto_reconnect && !i.no_retry) {
                let wait = [3u64, 5, 10, 20, 30][(i.retries as usize).min(4)];
                i.retries += 1;
                i.gen += 1;
                let g = i.gen;
                i.snap.phase = "reconnecting";
                i.snap.detail = format!("reintento en {wait} s");
                n.push(Notice::State(i.snap.clone()));
                let me = self.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_secs(wait));
                    let mut n = Vec::new();
                    {
                        let mut i = me.inner.lock().unwrap();
                        if i.gen == g && i.session.is_none() && i.want.is_some() {
                            i.want = Some(req);
                            me.start(&mut i, &mut n);
                        }
                    }
                    me.dispatch(n);
                });
            } else {
                i.want = None;
                let err = std::mem::take(&mut i.snap.error);
                i.snap = if err.is_empty() {
                    Snapshot { phase: "idle", ..Default::default() }
                } else {
                    Snapshot { phase: "error", error: err, ..Default::default() }
                };
                n.push(Notice::State(i.snap.clone()));
            }
        }
        self.dispatch(n);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_lines() {
        assert_eq!(proxy_status("HTTP proxy returned: 'HTTP/1.1 407 Proxy Authentication Required'"), Some((407, "407 Proxy Authentication Required".into())));
        assert_eq!(proxy_status("HTTP proxy returned: 'HTTP/1.0 309 Weird'").map(|x| x.0), Some(309));
        assert_eq!(proxy_status("HTTP proxy returned: 'Proxy-Agent: x'"), None);
        let last = (309u16, "309 Weird".to_string());
        assert_eq!(proxy_failure("HTTP proxy error", Some(&last)).as_deref(), Some("Proxy: 309 Weird"));
        assert!(proxy_failure("TCP connection established", Some(&last)).is_none());
        assert!(proxy_failure("HTTP proxy: do not recognize the authentication method required by proxy", None).is_some());
    }

    /// A 3xx/4xx proxy answer ends the session for good; a 5xx lets openvpn retry.
    #[test]
    fn proxy_refusal_stops_retrying() {
        for (code, stops) in [(309u16, true), (407, true), (403, true), (502, false)] {
            let v = Vpn::new(|_| {});
            let gen = {
                let mut i = v.inner.lock().unwrap();
                i.gen = 7;
                i.session = Some(Session { stdin: None, openvpn_pid: None, helper_spoke: true });
                i.gen
            };
            v.on_line(gen, &format!("O HTTP proxy returned: 'HTTP/1.1 {code} X'"));
            v.on_line(gen, "O HTTP proxy error");
            let i = v.inner.lock().unwrap();
            assert_eq!(i.no_retry, stops, "code {code}");
            assert!(i.snap.error.starts_with("Proxy:"), "code {code}: {}", i.snap.error);
        }
    }

    #[test]
    fn vpn_auth_failure_stops_retrying() {
        for line in ["O AUTH: Received control message: AUTH_FAILED", "M >PASSWORD:Verification Failed: 'Auth'", "M >PASSWORD:Verification Failed: 'HTTP Proxy'"] {
            let v = Vpn::new(|_| {});
            {
                let mut i = v.inner.lock().unwrap();
                i.gen = 3;
                i.session = Some(Session { stdin: None, openvpn_pid: None, helper_spoke: true });
            }
            v.on_line(3, line);
            assert!(v.inner.lock().unwrap().no_retry, "{line}");
        }
    }
}
