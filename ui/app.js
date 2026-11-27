"use strict";
const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const $ = (id) => document.getElementById(id);
const ACCENT = { idle: "#5B6573", connecting: "#FFB547", reconnecting: "#FFB547", disconnecting: "#FFB547", connected: "#2FD08A", error: "#FF5D5D" };
const LOG_MAX = 500;

let snap = { phase: "idle" };
let data = { profiles: [], proxies: [], settings: {} };
let sys = { installed: false, outdated: false, others: [] };
let logLines = [];

// ---------- small DOM helper (text only, never innerHTML with data) ----------
function h(tag, attrs, ...kids) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs || {})) {
    if (k === "class") el.className = v;
    else if (k.startsWith("on")) el.addEventListener(k.slice(2), v);
    else if (v === true) el.setAttribute(k, "");
    else if (v !== false && v != null) el.setAttribute(k, v);
  }
  for (const c of kids.flat()) if (c != null && c !== false) el.append(c.nodeType ? c : String(c));
  return el;
}
function icon(name, cls = "") {
  const s = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  s.setAttribute("class", "ic " + cls);
  const u = document.createElementNS("http://www.w3.org/2000/svg", "use");
  u.setAttribute("href", "#i-" + name);
  s.append(u);
  return s;
}

// ---------- formatting ----------
function bytes(n) {
  const u = ["B", "KB", "MB", "GB", "TB"];
  let i = 0;
  while (n >= 1024 && i < u.length - 1) { n /= 1024; i++; }
  const v = i === 0 ? String(Math.round(n)) : n < 10 ? n.toFixed(1) : String(Math.round(n));
  return [v, u[i]];
}
function clock(ms) {
  const s = Math.max(0, Math.floor(ms / 1000));
  const p = (x) => String(x).padStart(2, "0");
  return `${p(Math.floor(s / 3600))}:${p(Math.floor(s / 60) % 60)}:${p(s % 60)}`;
}
const PHASE = { idle: "Desconectado", connecting: "Conectando", reconnecting: "Reconectando", disconnecting: "Cortando", connected: "Conectado", error: "Sin conexión" };

function toast(msg) {
  const t = $("toast");
  t.textContent = msg;
  t.hidden = false;
  clearTimeout(toast.t);
  toast.t = setTimeout(() => (t.hidden = true), 3200);
}
async function call(cmd, args) {
  try { return await invoke(cmd, args); }
  catch (e) { toast(String(e)); throw e; }
}

// ---------- main view ----------
function renderSnap() {
  const p = snap.phase;
  document.body.dataset.phase = p;
  document.documentElement.style.setProperty("--accent", ACCENT[p] || ACCENT.idle);
  $("phase").textContent = PHASE[p] || p;
  const ring = $("ring");
  ring.setAttribute("aria-label", p === "idle" || p === "error" ? "Conectar" : "Cortar");
  ring.disabled = p === "disconnecting";
  const sub = $("sub");
  if (p === "connected") {
    sub.classList.remove("small");
    sub.textContent = clock(Date.now() - snap.since);
  } else {
    sub.classList.add("small");
    sub.textContent = p === "idle" ? (data.profiles.length ? "toca el anillo" : "importa un .ovpn en ajustes") : p === "error" ? "toca para reintentar" : snap.detail || "";
  }
  $("ip").textContent = p === "connected" ? [snap.ip, snap.remote && "→ " + snap.remote].filter(Boolean).join("  ") : "";
  const [rv, ru] = bytes(snap.rx_rate || 0), [tv, tu] = bytes(snap.tx_rate || 0);
  $("rx-rate").textContent = rv; $("rx-unit").textContent = ` ${ru}/s`;
  $("tx-rate").textContent = tv; $("tx-unit").textContent = ` ${tu}/s`;
  $("rx-tot").textContent = "Σ " + bytes(snap.rx || 0).join(" ");
  $("tx-tot").textContent = "Σ " + bytes(snap.tx || 0).join(" ");
  renderStrip();
}

function renderStrip() {
  const strip = $("strip"), btn = $("strip-btn");
  let kind = null, text = "", action = null, label = "";
  if (snap.error) {
    kind = "err"; text = snap.error; label = "LOG"; action = () => openView("log");
  } else if (sys.others.length && snap.phase !== "connected") {
    kind = "warn"; text = `Otro openvpn activo (PID ${sys.others[0]})`; label = "CERRAR";
    action = async () => { const v = await call("kill_other", { pid: sys.others[0] }); applyView(v); };
  } else if (!sys.installed && (snap.phase === "idle") && data.profiles.length) {
    kind = "info"; text = "Cada conexión pide contraseña"; label = "ARREGLAR"; action = install;
  } else if (sys.outdated && snap.phase === "idle") {
    kind = "info"; text = "Hay una versión nueva sin instalar"; label = "INSTALAR"; action = install;
  }
  strip.hidden = !kind;
  if (!kind) return;
  strip.className = "strip " + kind;
  $("strip-text").textContent = text;
  strip.title = text;
  btn.hidden = !action;
  btn.textContent = label;
  btn.onclick = action;
}

function renderChips() {
  const prof = data.profiles.find((x) => x.id === data.last_profile_id) || data.profiles[0];
  $("chip-profile-name").textContent = prof ? prof.name : "Sin perfil";
  const px = data.proxies.find((x) => x.id === data.last_proxy_id);
  $("chip-proxy-name").textContent = px ? px.name : "Directo";
  $("chip-proxy-kind").textContent = px ? (px.auth_type || "").toUpperCase() : "";
}

let ticker = null;
function tick() {
  clearInterval(ticker);
  if (snap.phase === "connected" && !document.hidden) {
    ticker = setInterval(() => ($("sub").textContent = clock(Date.now() - snap.since)), 1000);
  }
}
document.addEventListener("visibilitychange", tick);

function applyView(v) {
  snap = v.snap; data = v.data;
  sys = { installed: v.installed, outdated: v.outdated, others: v.others };
  renderSnap(); renderChips(); renderSettings(); tick();
}

$("ring").onclick = () => {
  if (snap.phase === "idle" || snap.phase === "error") {
    if (!data.profiles.length) { openView("settings"); return; }
    call("connect");
  } else call("disconnect");
};

// ---------- views ----------
function openView(name) {
  for (const v of ["main", "log", "settings"]) $("v-" + v).hidden = v !== name;
  if (name === "log") loadLog();
}
document.querySelectorAll("[data-back]").forEach((b) => (b.onclick = () => openView("main")));
$("b-log").onclick = () => openView("log");
$("b-settings").onclick = () => openView("settings");
document.addEventListener("keydown", (e) => {
  if (e.key !== "Escape") return;
  if (!$("sheet").hidden) closeSheet();
  else if ($("v-main").hidden) openView("main");
});

// ---------- log ----------
function logClass(l) {
  if (/error|fatal|failed|rechaz|denied|AUTH_FAILED|407/i.test(l)) return "e";
  if (/CONNECTED|Initialization Sequence Completed/.test(l)) return "s";
  if (/warn|RECONNECTING|restart/i.test(l)) return "w";
  return "";
}
function logLine(l) { const c = logClass(l); return c ? h("span", { class: c }, l + "\n") : document.createTextNode(l + "\n"); }
async function loadLog() {
  logLines = await invoke("get_log");
  const pre = $("log");
  pre.replaceChildren(...logLines.map(logLine));
  pre.scrollTop = pre.scrollHeight;
}
function appendLog(l) {
  if ($("v-log").hidden) return; // fetched fresh when opened
  const pre = $("log");
  const atEnd = pre.scrollTop + pre.clientHeight >= pre.scrollHeight - 30;
  pre.append(logLine(l));
  logLines.push(l);
  while (pre.childNodes.length > LOG_MAX) { pre.firstChild.remove(); logLines.shift(); }
  if (atEnd) pre.scrollTop = pre.scrollHeight;
}
$("b-copy").onclick = async () => {
  try { await navigator.clipboard.writeText(logLines.join("\n")); toast("Log copiado"); }
  catch { toast("No se pudo copiar"); }
};

// ---------- sheet ----------
function openSheet(...kids) {
  const s = $("sheet");
  s.replaceChildren(...kids.flat().filter((k) => k != null && k !== false));
  s.hidden = false; $("sheet-bg").hidden = false;
  const f = s.querySelector("input, select, button");
  if (f) f.focus();
}
function closeSheet() { $("sheet").hidden = true; $("sheet-bg").hidden = true; }
$("sheet-bg").onclick = closeSheet;

$("chip-profile").onclick = () => {
  if (!data.profiles.length) { openView("settings"); return; }
  openSheet(
    h("h2", {}, icon("shield", "accent-ic"), "Perfil"),
    data.profiles.map((p) => h("button", { class: "opt", onclick: async () => { closeSheet(); applyView(await call("select_profile", { id: p.id })); } },
      p.name, p.id === data.last_profile_id ? icon("check", "tick") : null)),
  );
};
$("chip-proxy").onclick = () => {
  const pick = async (id) => { closeSheet(); applyView(await call("select_proxy", { id })); };
  openSheet(
    h("h2", {}, icon("proxy", "proxy-ic"), "Proxy"),
    h("button", { class: "opt", onclick: () => pick("") }, "Directo", !data.last_proxy_id ? icon("check", "tick") : null),
    data.proxies.map((p) => h("button", { class: "opt", onclick: () => pick(p.id) },
      p.name, h("span", { class: "meta mono" }, (p.auth_type || "").toUpperCase()), p.id === data.last_proxy_id ? icon("check", "tick") : null)),
    !data.proxies.length ? h("div", { class: "note" }, "Añade proxies en ajustes.") : null,
  );
};

// ---------- settings ----------
function renderSettings() {
  const pl = $("profiles");
  pl.replaceChildren(...(data.profiles.length ? data.profiles.map((p) => {
    const px = data.proxies.find((x) => x.id === p.proxy_id);
    const remote = (p.ovpn_content.match(/^\s*remote\s+(\S+)(?:\s+(\d+))?/m) || [])[1] || "";
    const meta = [remote, p.username ? "usuario ✓" : null, px ? "→ " + px.name : null].filter(Boolean).join(" · ");
    return h("div", { class: "card" },
      h("div", { class: "badge g" }, (p.name[0] || "?").toUpperCase()),
      h("div", { class: "card-main" }, h("span", { class: "card-name" }, p.name), h("span", { class: "card-meta mono" }, meta)),
      h("button", { class: "icon-btn", "aria-label": "Editar " + p.name, onclick: () => editProfile(p) }, icon("edit")));
  }) : [h("div", { class: "empty" }, "Ninguno todavía")]));

  const xl = $("proxies");
  xl.replaceChildren(...(data.proxies.length ? data.proxies.map((p) =>
    h("div", { class: "card" },
      h("div", { class: "badge p" }, icon("proxy")),
      h("div", { class: "card-main" }, h("span", { class: "card-name" }, p.name),
        h("span", { class: "card-meta mono" }, `${p.host}:${p.port || "8080"}${p.auth_type ? " · " + p.auth_type.toUpperCase() : ""}`)),
      h("button", { class: "icon-btn", "aria-label": "Editar " + p.name, onclick: () => editProxy(p) }, icon("edit"))),
  ) : [h("div", { class: "empty" }, "Ninguno: conexión directa")]));

  const s = data.settings || {};
  $("s-dns").checked = !!s.dns_override;
  $("s-retry").checked = !!s.auto_reconnect;
  $("s-auto").checked = !!s.connect_on_start;
  const ib = $("b-install");
  ib.classList.toggle("ok", sys.installed && !sys.outdated);
  $("install-text").textContent = sys.outdated ? "Instalar versión nueva" : sys.installed ? "Sin contraseña ✓" : "Conectar sin contraseña";
}

for (const [id, key] of [["s-dns", "dns_override"], ["s-retry", "auto_reconnect"], ["s-auto", "connect_on_start"]]) {
  $(id).onchange = async (e) => {
    const settings = { ...data.settings, [key]: e.target.checked };
    applyView(await call("save_settings", { settings }));
    if (key === "dns_override" && snap.phase === "connected") toast("Se aplica en la próxima conexión");
  };
}

async function install() {
  if (sys.installed && !sys.outdated) return;
  try { applyView(await call("install")); toast("Listo: conectar ya no pide contraseña"); } catch {}
}
$("b-install").onclick = install;
$("b-quit").onclick = () => invoke("quit_app");

function field(label, input, cls = "s3") { return h("label", { class: cls }, label, input); }
function proxySelect(cur) {
  return h("select", {}, h("option", { value: "" }, "Directo"),
    data.proxies.map((x) => h("option", { value: x.id, selected: x.id === cur }, x.name)));
}

$("b-import").onclick = async () => {
  let r;
  try { r = await call("import_ovpn"); } catch { return; }
  if (!r) return;
  const im = r.imported;
  let proxyId = "";
  // a proxy inside the .ovpn becomes a saved proxy (or reuses an identical one)
  if (im.proxy_host) {
    const same = data.proxies.find((x) => x.host === im.proxy_host && String(x.port) === String(im.proxy_port));
    if (same) proxyId = same.id;
    else {
      const v = await call("save_proxy", { proxy: { id: "", name: im.proxy_host, host: im.proxy_host, port: im.proxy_port, auth_type: im.proxy_auth, username: im.proxy_user, password: im.proxy_pass } });
      applyView(v);
      proxyId = (v.data.proxies.find((x) => x.host === im.proxy_host) || {}).id || "";
    }
  }
  editProfile({ id: "", name: r.name, ovpn_content: im.content, username: im.username, password: im.password, proxy_id: proxyId }, im.missing);
};

function editProfile(p, missing = []) {
  const name = h("input", { value: p.name, maxlength: 40 });
  const user = h("input", { value: p.username || "", autocomplete: "off", spellcheck: "false" });
  const pass = h("input", { type: "password", value: p.password || "", autocomplete: "off" });
  const px = proxySelect(p.proxy_id);
  let content = p.ovpn_content;
  const save = async () => {
    try {
      applyView(await call("save_profile", { profile: { ...p, name: name.value.trim(), username: user.value.trim(), password: pass.value, proxy_id: px.value, ovpn_content: content } }));
      closeSheet();
    } catch {}
  };
  const reimport = async () => {
    let r; try { r = await call("import_ovpn"); } catch { return; }
    if (!r) return;
    content = r.imported.content;
    if (r.imported.username) { user.value = r.imported.username; pass.value = r.imported.password; }
    toast("Configuración reemplazada; guarda para aplicarla");
  };
  const del = async () => {
    if (!confirm(`¿Borrar el perfil «${p.name}»?`)) return;
    applyView(await call("delete_profile", { id: p.id })); closeSheet();
  };
  openSheet(
    h("h2", {}, icon("shield", "accent-ic"), p.id ? "Perfil" : "Nuevo perfil"),
    h("div", { class: "form" }, field("nombre", name), field("usuario VPN", user, "s2"), field("clave", pass, ""), field("proxy por defecto", px)),
    missing.length ? h("div", { class: "note warn" }, "No encontré: " + missing.join(", ")) : null,
    p.id ? h("button", { class: "file-btn", onclick: reimport }, icon("retry"), "Reemplazar .ovpn") : null,
    h("div", { class: "row" },
      p.id ? h("button", { class: "btn del", "aria-label": "Borrar perfil", onclick: del }, icon("trash")) : null,
      h("button", { class: "btn ghost", onclick: closeSheet }, "Cancelar"),
      h("button", { class: "btn primary", onclick: save }, "Guardar")),
  );
}

function editProxy(p) {
  p = p || { id: "", name: "", host: "", port: "", auth_type: "", username: "", password: "" };
  const name = h("input", { value: p.name, maxlength: 30 });
  const host = h("input", { value: p.host, spellcheck: "false" });
  const port = h("input", { value: p.port, inputmode: "numeric", placeholder: "8080" });
  const user = h("input", { value: p.username, autocomplete: "off", spellcheck: "false" });
  const pass = h("input", { type: "password", value: p.password, autocomplete: "off" });
  let auth = p.auth_type || "";
  const seg = h("div", { class: "seg s3" });
  const credRow = [];
  const drawSeg = () => {
    seg.replaceChildren(...[["", "Sin auth"], ["basic", "Basic"], ["ntlm", "NTLM"]].map(([v, l]) =>
      h("button", { "aria-pressed": String(auth === v), onclick: () => { auth = v; drawSeg(); } }, l)));
    credRow.forEach((el) => (el.hidden = !auth));
  };
  const fUser = field("usuario", user, "s2"), fPass = field("clave", pass, "");
  credRow.push(fUser, fPass);
  drawSeg();
  const save = async () => {
    try {
      applyView(await call("save_proxy", { proxy: { ...p, name: name.value.trim() || host.value.trim(), host: host.value.trim(), port: port.value.trim(), auth_type: auth, username: user.value.trim(), password: pass.value } }));
      closeSheet();
    } catch {}
  };
  const del = async () => {
    if (!confirm(`¿Borrar el proxy «${p.name}»?`)) return;
    applyView(await call("delete_proxy", { id: p.id })); closeSheet();
  };
  openSheet(
    h("h2", {}, icon("proxy", "proxy-ic"), p.id ? "Proxy" : "Nuevo proxy"),
    h("div", { class: "form" }, field("nombre", name), field("host", host, "s2"), field("puerto", port, ""), seg, fUser, fPass),
    h("div", { class: "row" },
      p.id ? h("button", { class: "btn del", "aria-label": "Borrar proxy", onclick: del }, icon("trash")) : null,
      h("button", { class: "btn ghost", onclick: closeSheet }, "Cancelar"),
      h("button", { class: "btn primary", onclick: save }, "Guardar")),
  );
}
$("b-add-proxy").onclick = () => editProxy(null);

// ---------- events ----------
listen("vpn", (e) => {
  const prev = snap.phase;
  snap = e.payload;
  renderSnap();
  if (prev !== snap.phase) {
    tick();
    // phase changed: other openvpn processes / install state may have changed too
    invoke("get_state").then((v) => { sys = { installed: v.installed, outdated: v.outdated, others: v.others }; renderStrip(); });
  }
});
listen("log", (e) => appendLog(e.payload));
listen("data", (e) => { data = e.payload; renderChips(); renderSettings(); });

invoke("get_state").then(applyView);
