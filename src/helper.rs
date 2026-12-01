//! Root side, run as `pkexec openvpn-gui --helper`.
//!
//! Protocol over the helper's stdin/stdout (one line each):
//!   GUI -> helper: first line `{"config": "..."}`, then raw management commands.
//!   helper -> GUI: `M <management line>`, `O <openvpn output>`, `H <helper event>`.
//!
//! The GUI's pipe is openvpn's lifeline: when stdin closes (the GUI quit, crashed or
//! was killed) the helper stops openvpn and removes its files. openvpn also gets
//! PDEATHSIG, so killing the helper itself takes openvpn down too. No orphans.

use crate::ovpn;
use crate::split;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const RUN_DIR: &str = "/run/openvpn-gui";
const OPENVPN: &[&str] = &["/usr/sbin/openvpn", "/usr/bin/openvpn", "/usr/local/sbin/openvpn"];

type Out = Arc<Mutex<std::io::Stdout>>;

fn emit(out: &Out, kind: char, line: &str) {
    let mut o = out.lock().unwrap();
    // the GUI may be gone; nothing to do about write errors then
    let _ = writeln!(o, "{kind} {line}");
    let _ = o.flush();
}

pub fn find_openvpn() -> Option<&'static str> {
    OPENVPN.iter().copied().find(|p| Path::new(p).exists())
}

fn kill(pid: i32, sig: i32) {
    unsafe {
        libc::kill(pid, sig);
    }
}

fn alive(pid: i32) -> bool {
    unsafe { libc::kill(pid, 0) == 0 }
}

pub fn run() -> i32 {
    if unsafe { libc::geteuid() } != 0 {
        eprintln!("--helper must run as root (through pkexec)");
        return 2;
    }
    let out: Out = Arc::new(Mutex::new(std::io::stdout()));
    let stdin = std::io::stdin();
    let mut input = stdin.lock();

    let mut first = String::new();
    if input.read_line(&mut first).unwrap_or(0) == 0 {
        return 0;
    }
    let req = serde_json::from_str::<serde_json::Value>(&first).ok();
    let split_spec: split::Spec = req
        .as_ref()
        .and_then(|v| v.get("split").cloned())
        .and_then(|s| serde_json::from_value(s).ok())
        .unwrap_or_default();
    let cfg = match req.as_ref().and_then(|v| v.get("config").and_then(|c| c.as_str()).map(str::to_string)) {
        Some(c) => c,
        None => {
            emit(&out, 'H', "error bad request");
            return 2;
        }
    };
    let (cfg, dropped) = ovpn::sanitize(&cfg);
    if !dropped.is_empty() {
        emit(&out, 'H', &format!("dropped {}", dropped.join(",")));
    }

    let Some(bin) = find_openvpn() else {
        emit(&out, 'H', "error openvpn no está instalado");
        return 3;
    };

    // leftovers of helpers that were killed hard (their openvpn died with them)
    if let Ok(rd) = std::fs::read_dir(RUN_DIR) {
        for e in rd.flatten() {
            if let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<i32>().ok()) {
                if !alive(pid) {
                    let _ = std::fs::remove_dir_all(e.path());
                }
            }
        }
    }

    // /run/openvpn-gui/<pid>/ , root only
    let dir = PathBuf::from(RUN_DIR).join(std::process::id().to_string());
    let mk = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir);
    let _ = std::fs::set_permissions(RUN_DIR, std::os::unix::fs::PermissionsExt::from_mode(0o700));
    if let Err(e) = mk {
        emit(&out, 'H', &format!("error {RUN_DIR}: {e}"));
        return 3;
    }
    let cfg_path = dir.join("client.ovpn");
    let sock = dir.join("mgmt.sock");
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&cfg_path)
        .and_then(|mut f| f.write_all(cfg.as_bytes()));
    if let Err(e) = written {
        emit(&out, 'H', &format!("error config: {e}"));
        let _ = std::fs::remove_dir_all(&dir);
        return 3;
    }

    // split tunnel: routes and DNS domains on the local uplink, undone when we leave
    let split_emit: Arc<dyn Fn(&str) + Send + Sync> = {
        let o = out.clone();
        Arc::new(move |l: &str| emit(&o, 'H', l))
    };
    let split = Arc::new(Mutex::new(split::Split::start(split_spec, split_emit.clone())));
    let split_down = |s: &Mutex<Option<Arc<split::Split>>>| {
        if let Some(x) = s.lock().unwrap().take() {
            x.cleanup();
        }
    };

    let mut cmd = Command::new(bin);
    cmd.arg("--config")
        .arg(&cfg_path)
        // after --config, so nothing in the file can override these
        .arg("--management")
        .arg(&sock)
        .arg("unix")
        .args(["--management-hold", "--management-query-passwords", "--suppress-timestamps", "--verb", "3"])
        .current_dir(&dir)
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    unsafe {
        cmd.pre_exec(|| {
            // spawned from the main thread, which lives as long as the helper
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            emit(&out, 'H', &format!("error spawn openvpn: {e}"));
            split_down(&split);
            let _ = std::fs::remove_dir_all(&dir);
            return 3;
        }
    };
    let pid = child.id() as i32;
    emit(&out, 'H', &format!("pid {pid}"));

    for stream in [child.stdout.take().map(|s| Box::new(s) as Box<dyn std::io::Read + Send>), child.stderr.take().map(|s| Box::new(s) as Box<dyn std::io::Read + Send>)]
        .into_iter()
        .flatten()
    {
        let out = out.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stream).lines().map_while(Result::ok) {
                emit(&out, 'O', &line);
            }
        });
    }

    // Reaper: when openvpn exits, report and leave. Owns the Child.
    {
        let out = out.clone();
        let dir = dir.clone();
        let split = split.clone();
        std::thread::spawn(move || {
            let st = child.wait();
            split_down(&split);
            let code = st.ok().and_then(|s| s.code()).unwrap_or(-1);
            emit(&out, 'H', &format!("exit {code}"));
            let _ = std::fs::remove_dir_all(&dir);
            std::process::exit(0);
        });
    }

    // Management socket: openvpn creates it right away (it waits in --management-hold).
    let deadline = Instant::now() + Duration::from_secs(15);
    let mgmt = loop {
        match UnixStream::connect(&sock) {
            Ok(s) => break Some(s),
            Err(_) if Instant::now() < deadline && alive(pid) => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => {
                emit(&out, 'H', &format!("error management: {e}"));
                break None;
            }
        }
    };
    let mut mgmt_w = mgmt.as_ref().and_then(|s| s.try_clone().ok());
    if let Some(s) = mgmt {
        let o = out.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(s).lines().map_while(Result::ok) {
                emit(&o, 'M', &line);
            }
        });
        emit(&out, 'H', "ready");
    }

    // GUI -> management, until the GUI goes away.
    let mut line = String::new();
    loop {
        line.clear();
        match input.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                // "#split {json}": new split-tunnel list while connected (not for openvpn)
                if let Some(js) = line.strip_prefix("#split ") {
                    let spec = serde_json::from_str(js.trim()).unwrap_or_default();
                    split_down(&split);
                    *split.lock().unwrap() = split::Split::start(spec, split_emit.clone());
                    continue;
                }
                if let Some(w) = mgmt_w.as_mut() {
                    if w.write_all(line.as_bytes()).is_err() {
                        mgmt_w = None;
                    }
                }
            }
        }
    }

    // Lifeline cut: polite stop (runs the DNS down hook), then force.
    if let Some(w) = mgmt_w.as_mut() {
        let _ = w.write_all(b"signal SIGTERM\n");
    }
    for (wait, sig) in [(5, libc::SIGTERM), (3, libc::SIGKILL)] {
        let t = Instant::now();
        while alive(pid) && t.elapsed() < Duration::from_secs(wait) {
            std::thread::sleep(Duration::from_millis(100));
        }
        if !alive(pid) {
            break;
        }
        kill(pid, sig);
    }
    // the reaper thread exits the process once openvpn is gone
    std::thread::sleep(Duration::from_secs(2));
    split_down(&split);
    let _ = std::fs::remove_dir_all(&dir);
    0
}

/// `--kill-openvpn PID`: stop a stray openvpn (e.g. left by the old app). Refuses
/// anything that is not an openvpn process.
pub fn kill_openvpn(pid: &str) -> i32 {
    let Ok(pid) = pid.parse::<i32>() else { return 2 };
    if pid <= 1 {
        return 2;
    }
    let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
    if comm.trim() != "openvpn" {
        eprintln!("{pid} is not openvpn");
        return 2;
    }
    kill(pid, libc::SIGTERM);
    let t = Instant::now();
    while alive(pid) && t.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(100));
    }
    if alive(pid) {
        kill(pid, libc::SIGKILL);
    }
    0
}
