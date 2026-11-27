//! .ovpn handling: import (extract credentials/proxy, inline external files),
//! build the config we hand to openvpn, and the root helper's sanitizer.

use crate::store::{Profile, Proxy, Settings};
use serde::Serialize;
use std::path::Path;

/// Splits a config line the way openvpn's parse_line does (quotes, backslash escapes).
pub fn tokens(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut has = false;
    let mut quote: Option<char> = None;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match quote {
            Some(q) if c == q => quote = None,
            Some('"') if c == '\\' => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            Some(_) => cur.push(c),
            None => match c {
                '"' | '\'' => {
                    quote = Some(c);
                    has = true;
                }
                '\\' => {
                    if let Some(n) = chars.next() {
                        cur.push(n);
                        has = true;
                    }
                }
                c if c.is_whitespace() => {
                    if has {
                        out.push(std::mem::take(&mut cur));
                        has = false;
                    }
                }
                '#' | ';' if !has => break,
                c => {
                    cur.push(c);
                    has = true;
                }
            },
        }
    }
    if has {
        out.push(cur);
    }
    out
}

/// Directive name as openvpn sees it ("--Up" is not valid, but "--up" and "\"up\"" are).
fn directive(line: &str) -> Option<String> {
    let t = tokens(line.trim());
    let first = t.first()?;
    Some(first.strip_prefix("--").unwrap_or(first).to_string())
}

/// Inline block opener: "<ca>" -> "ca"
fn block_open(line: &str) -> Option<&str> {
    let l = line.trim();
    if l.starts_with('<') && l.ends_with('>') && !l.starts_with("</") {
        Some(&l[1..l.len() - 1])
    } else {
        None
    }
}

#[derive(Serialize, Default, Debug)]
pub struct Imported {
    pub content: String,
    pub username: String,
    pub password: String,
    pub proxy_host: String,
    pub proxy_port: String,
    pub proxy_auth: String,
    pub proxy_user: String,
    pub proxy_pass: String,
    /// files referenced by the config that could not be inlined
    pub missing: Vec<String>,
}

fn read_creds(path: &str, base: Option<&Path>) -> Option<(String, String)> {
    let p = Path::new(path);
    let full = if p.is_absolute() { p.to_path_buf() } else { base?.join(p) };
    let s = std::fs::read_to_string(full).ok()?;
    let mut l = s.lines();
    Some((l.next()?.trim().to_string(), l.next().unwrap_or("").trim().to_string()))
}

fn creds_from_block(lines: &[String]) -> (String, String) {
    let mut it = lines.iter().map(|s| s.trim().to_string());
    (it.next().unwrap_or_default(), it.next().unwrap_or_default())
}

/// Directives whose argument is a file we can inline as <name>...</name>.
const INLINABLE: &[&str] = &["ca", "cert", "key", "tls-auth", "tls-crypt", "tls-crypt-v2", "extra-certs", "dh", "secret", "crl-verify"];

pub fn import(text: &str, base: Option<&Path>) -> Imported {
    let mut r = Imported::default();
    let mut out: Vec<String> = Vec::new();
    let mut lines = text.lines().map(|l| l.trim_end_matches('\r').to_string());
    while let Some(line) = lines.next() {
        if let Some(tag) = block_open(&line) {
            let tag = tag.to_string();
            let mut body = Vec::new();
            for l in lines.by_ref() {
                if l.trim() == format!("</{tag}>") {
                    break;
                }
                body.push(l);
            }
            match tag.as_str() {
                "auth-user-pass" => (r.username, r.password) = creds_from_block(&body),
                "http-proxy-user-pass" => (r.proxy_user, r.proxy_pass) = creds_from_block(&body),
                _ => {
                    out.push(format!("<{tag}>"));
                    out.extend(body);
                    out.push(format!("</{tag}>"));
                }
            }
            continue;
        }
        let t = tokens(&line);
        let Some(d) = t.first().map(|f| f.strip_prefix("--").unwrap_or(f).to_string()) else {
            out.push(line);
            continue;
        };
        match d.as_str() {
            "auth-user-pass" => {
                if let Some(f) = t.get(1) {
                    if let Some((u, p)) = read_creds(f, base) {
                        (r.username, r.password) = (u, p);
                    } else {
                        r.missing.push(f.clone());
                    }
                }
                // re-added at connect time; credentials go through the management socket
                out.push("#auth-user-pass".into());
            }
            "http-proxy" => {
                r.proxy_host = t.get(1).cloned().unwrap_or_default();
                r.proxy_port = t.get(2).cloned().unwrap_or_default();
                if let Some(f) = t.get(3) {
                    if f != "auto" && f != "auto-nct" && f != "stdin" {
                        if let Some((u, p)) = read_creds(f, base) {
                            (r.proxy_user, r.proxy_pass) = (u, p);
                        }
                    }
                }
                r.proxy_auth = match t.get(4).map(|s| s.to_lowercase()) {
                    Some(a) if a.starts_with("ntlm") => "ntlm".into(),
                    Some(a) if a == "basic" => "basic".into(),
                    _ if !r.proxy_user.is_empty() => "basic".into(),
                    _ => String::new(),
                };
            }
            "http-proxy-user-pass" => {
                if let Some((u, p)) = t.get(1).and_then(|f| read_creds(f, base)) {
                    (r.proxy_user, r.proxy_pass) = (u, p);
                }
            }
            d if INLINABLE.contains(&d) && t.len() >= 2 && t[1] != "[inline]" => {
                let p = Path::new(&t[1]);
                let full = if p.is_absolute() { Some(p.to_path_buf()) } else { base.map(|b| b.join(p)) };
                match full.and_then(|f| std::fs::read_to_string(f).ok()) {
                    Some(body) => {
                        out.push(format!("<{d}>"));
                        out.push(body.trim_end().to_string());
                        out.push(format!("</{d}>"));
                        if (d == "tls-auth" || d == "secret") && t.len() >= 3 {
                            out.push(format!("key-direction {}", t[2]));
                        }
                    }
                    None => {
                        r.missing.push(t[1].clone());
                        out.push(line);
                    }
                }
            }
            _ => out.push(line),
        }
    }
    r.content = out.join("\n");
    r
}

/// True if the stored profile needs a username/password (it had auth-user-pass).
pub fn needs_auth(content: &str) -> bool {
    content.lines().any(|l| l.trim() == "#auth-user-pass")
}

/// Final config sent to the helper. Secrets are not in it: openvpn asks for them
/// over the management channel (`--management-query-passwords`).
pub fn build(p: &Profile, proxy: Option<&Proxy>, s: &Settings) -> String {
    let mut c = String::with_capacity(p.ovpn_content.len() + 256);
    for line in p.ovpn_content.lines() {
        let d = directive(line);
        // anything we manage ourselves
        if matches!(d.as_deref(), Some("auth-user-pass" | "http-proxy" | "http-proxy-user-pass" | "providers")) {
            continue;
        }
        c.push_str(line);
        c.push('\n');
    }
    c.push_str("\n# --- openvpn-gui ---\n");
    if needs_auth(&p.ovpn_content) || !p.username.is_empty() {
        c.push_str("auth-user-pass\n");
        c.push_str("auth-retry none\n");
    }
    if let Some(px) = proxy.filter(|x| !x.host.trim().is_empty()) {
        let port = if px.port.trim().is_empty() { "8080" } else { px.port.trim() };
        match px.auth_type.as_str() {
            "ntlm" => {
                c.push_str(&format!("http-proxy {} {} stdin ntlm2\n", px.host.trim(), port));
                // NTLM needs MD4, which lives in OpenSSL 3's legacy provider
                c.push_str("providers legacy default\n");
            }
            "basic" => c.push_str(&format!("http-proxy {} {} stdin basic\n", px.host.trim(), port)),
            _ => c.push_str(&format!("http-proxy {} {}\n", px.host.trim(), port)),
        }
    }
    if s.dns_override {
        c.push_str("pull-filter ignore \"dhcp-option DNS\"\n");
        c.push_str("pull-filter ignore \"dns server\"\n");
        c.push_str("dns server 1 address 1.1.1.1 8.8.8.8\n");
    }
    c
}

// ---------- root helper side ----------

/// Directives that run programs, load code, or write files. The helper runs openvpn as
/// root on behalf of any local user, so none of these may reach it.
const FORBIDDEN: &[&str] = &[
    "up", "down", "route-up", "route-pre-down", "ipchange", "client-connect", "client-disconnect",
    "learn-address", "tls-verify", "auth-user-pass-verify", "tls-crypt-v2-verify", "plugin",
    "script-security", "dns-updown", "iproute", "daemon", "log", "log-append", "syslog", "writepid",
    "status", "cd", "chroot", "config", "tmp-dir", "askpass", "engine", "pkcs11-providers",
    "tls-export-cert", "ifconfig-pool-persist", "replay-persist", "port-share", "client-config-dir",
    "auth-gen-token-secret", "user", "group", "setcon", "mktun", "rmtun", "genkey", "show-gateway",
    "test-crypto", "management", "auth-user-pass-optional",
];

/// Strips dangerous directives. Returns the cleaned config and what was dropped.
pub fn sanitize(cfg: &str) -> (String, Vec<String>) {
    let mut out = String::with_capacity(cfg.len());
    let mut dropped = Vec::new();
    let mut in_block: Option<String> = None;
    let mut skip_block: Option<String> = None;
    for line in cfg.lines() {
        if let Some(tag) = &skip_block {
            if line.trim() == format!("</{tag}>") {
                skip_block = None;
            }
            continue;
        }
        if let Some(tag) = &in_block {
            if line.trim() == format!("</{tag}>") {
                in_block = None;
            }
            out.push_str(line);
            out.push('\n');
            continue;
        }
        if let Some(tag) = block_open(line) {
            // only data blocks; an inline <auth-user-pass> etc. is harmless, but a block
            // named after a forbidden directive is not
            if FORBIDDEN.contains(&tag) {
                dropped.push(format!("<{tag}>"));
                skip_block = Some(tag.to_string());
            } else {
                in_block = Some(tag.to_string());
                out.push_str(line);
                out.push('\n');
            }
            continue;
        }
        let t = tokens(line.trim());
        let Some(first) = t.first() else {
            out.push_str(line);
            out.push('\n');
            continue;
        };
        let d = first.strip_prefix("--").unwrap_or(first);
        let bad = FORBIDDEN.contains(&d)
            || d.starts_with("management")
            || (d == "providers" && t[1..].iter().any(|p| !matches!(p.as_str(), "legacy" | "default" | "base" | "fips")))
            || (d == "auth-user-pass" && t.len() > 1)
            || (d == "http-proxy" && t.get(3).is_some_and(|f| !matches!(f.as_str(), "stdin" | "auto" | "auto-nct")))
            || (d == "http-proxy-user-pass" && t.len() > 1);
        if bad {
            dropped.push(d.to_string());
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    (out, dropped)
}

/// Quote a value for a management-interface command.
pub fn mgmt_quote(s: &str) -> String {
    let mut q = String::with_capacity(s.len() + 2);
    q.push('"');
    for c in s.chars() {
        if c == '"' || c == '\\' {
            q.push('\\');
        }
        if c != '\n' && c != '\r' {
            q.push(c);
        }
    }
    q.push('"');
    q
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenizer() {
        assert_eq!(tokens("  up /tmp/x.sh  "), vec!["up", "/tmp/x.sh"]);
        assert_eq!(tokens("\"up\" '/tmp/a b'"), vec!["up", "/tmp/a b"]);
        assert_eq!(tokens("u\\p x"), vec!["up", "x"]);
        assert_eq!(tokens("# up x"), Vec::<String>::new());
        assert_eq!(tokens("remote a 1194 # c"), vec!["remote", "a", "1194"]);
        assert_eq!(tokens("remote a#b 1"), vec!["remote", "a#b", "1"]);
    }

    #[test]
    fn sanitizer_blocks_scripts() {
        let cfg = "client\n<up>\nrm -rf /\n</up>\nup /tmp/x\n\"down\" /tmp/y\n--route-up z\nu\\p q\nscript-security 3\nplugin a.so\nproviders /tmp/evil.so\nproviders legacy default\nmanagement-hold\nremote a 1\n<ca>\nup inside block is data\n</ca>\n";
        let (out, dropped) = sanitize(cfg);
        assert!(out.contains("client\n") && out.contains("remote a 1\n") && out.contains("providers legacy default\n"));
        assert!(out.contains("up inside block is data"));
        for d in ["/tmp/x", "/tmp/y", "route-up", "u\\p", "script-security", "a.so", "evil", "management-hold"] {
            assert!(!out.contains(d), "{d} leaked:\n{out}");
        }
        assert!(!out.contains("rm -rf"));
        assert_eq!(dropped.len(), 9);
    }

    #[test]
    fn import_extracts_and_builds() {
        let dir = std::env::temp_dir().join(format!("ovpn-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("pass.txt"), "alice\ns3cret\n").unwrap();
        std::fs::write(dir.join("ca.crt"), "-----BEGIN CERTIFICATE-----\nX\n-----END CERTIFICATE-----\n").unwrap();
        let src = "client\nremote vpn.example 1194\nca ca.crt\nauth-user-pass pass.txt\nhttp-proxy 10.0.0.1 3128 pass.txt ntlm\n";
        let r = import(src, Some(&dir));
        assert_eq!((r.username.as_str(), r.password.as_str()), ("alice", "s3cret"));
        assert_eq!((r.proxy_host.as_str(), r.proxy_auth.as_str()), ("10.0.0.1", "ntlm"));
        assert!(r.content.contains("<ca>\n-----BEGIN CERTIFICATE-----"));
        assert!(r.missing.is_empty());
        let prof = Profile { ovpn_content: r.content, username: r.username, ..Default::default() };
        let px = Proxy { host: "10.0.0.1".into(), port: "3128".into(), auth_type: "ntlm".into(), ..Default::default() };
        let cfg = build(&prof, Some(&px), &Settings::default());
        assert!(cfg.contains("auth-user-pass\n") && cfg.contains("http-proxy 10.0.0.1 3128 stdin ntlm2\n"));
        assert!(cfg.contains("providers legacy default\n"));
        assert!(!cfg.contains("s3cret"));
        let (clean, dropped) = sanitize(&cfg);
        assert!(dropped.is_empty(), "{dropped:?}");
        assert_eq!(clean.trim_end(), cfg.trim_end());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn quoting() {
        assert_eq!(mgmt_quote("a\"b\\c"), "\"a\\\"b\\\\c\"");
    }
}
