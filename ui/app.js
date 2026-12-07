"use strict";
const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const $ = (id) => document.getElementById(id);
const ACCENT = { idle: "#5B6573", connecting: "#FFB547", reconnecting: "#FFB547", disconnecting: "#FFB547", connected: "#2FD08A", error: "#FF5D5D" };
const LOG_MAX = 500;

let snap = { phase: "idle" };
let data = { profiles: [], proxies: [], settings: {} };
let sys = { installed: false, outdated: false, others: [] };
let ap = { available: false, active: false, clients: [] };
let apCfg = null;   // { configured, ssid, password, band } — read when the AP view opens
let showPw = false;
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
  if (v.ap) ap = v.ap;
  renderSnap(); renderChips(); renderSettings(); renderAp(); renderSplit(); tick();
}

$("ring").onclick = () => {
  if (snap.phase === "idle" || snap.phase === "error") {
    if (!data.profiles.length) { openView("settings"); return; }
    call("connect");
  } else call("disconnect");
};

// ---------- views ----------
function openView(name) {
  for (const v of ["main", "log", "settings", "ap", "split"]) $("v-" + v).hidden = v !== name;
  if (name === "log") loadLog();
  if (name === "ap") loadApConfig();
}
document.querySelectorAll("[data-back]").forEach((b) => (b.onclick = () => openView("main")));
document.querySelectorAll("[data-back-to]").forEach((b) => (b.onclick = () => openView(b.dataset.backTo)));
$("b-log").onclick = () => openView("log");
$("b-settings").onclick = () => openView("settings");
document.addEventListener("keydown", (e) => {
  if (e.key !== "Escape") return;
  if (!$("sheet").hidden) closeSheet();
  else if (!$("v-split").hidden) openView("settings");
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
  $("s-ap").checked = !!s.ap_with_vpn;
  $("s-boot").checked = s.autostart !== false;
  $("tg-ap").hidden = !ap.available;
  const ib = $("b-install");
  ib.classList.toggle("ok", sys.installed && !sys.outdated);
  $("install-text").textContent = sys.outdated ? "Instalar versión nueva" : sys.installed ? "Sin contraseña ✓" : "Conectar sin contraseña";
}

for (const [id, key] of [["s-dns", "dns_override"], ["s-retry", "auto_reconnect"], ["s-auto", "connect_on_start"], ["s-ap", "ap_with_vpn"], ["s-boot", "autostart"]]) {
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

// ---------- access point ----------
function ago(sec) {
  if (sec < 60) return `${sec} s`;
  const m = Math.floor(sec / 60);
  if (m < 60) return `${m} m`;
  return `${Math.floor(m / 60)} h ${m % 60} m`;
}
function signalBars(dbm, online) {
  // lit bars out of 4
  const n = !online ? 0 : dbm >= -55 ? 4 : dbm >= -65 ? 3 : dbm >= -75 ? 2 : 1;
  const col = n >= 3 ? "#36D1C4" : "#FFB547";
  const s = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  s.setAttribute("width", "18"); s.setAttribute("height", "18"); s.setAttribute("viewBox", "0 0 24 24");
  s.setAttribute("class", "sig"); s.setAttribute("role", "img"); s.setAttribute("aria-label", `Señal ${dbm} dBm`);
  [[3, 15, 5], [8.5, 11, 9], [14, 7, 13], [19.5, 3, 17]].forEach(([x, y, hgt], i) => {
    const r = document.createElementNS("http://www.w3.org/2000/svg", "rect");
    r.setAttribute("x", x); r.setAttribute("y", y); r.setAttribute("width", "3"); r.setAttribute("height", hgt);
    r.setAttribute("fill", i < n ? col : "#2A3442");
    s.append(r);
  });
  return s;
}
const PHONE = /android|iphone|ipad|phone|galaxy|redmi|xiaomi|poco|pixel|moto|huawei|honor|oppo|vivo|realme|samsung|sm-/i;
function clientName(c) { return (data.client_names || {})[c.mac] || c.host || c.mac; }
function rate(b) { const [v, u] = bytes(b); return `${v} ${u}/s`; }

function renderAp() {
  document.body.classList.toggle("has-ap", !!ap.available);
  $("ap-card").hidden = !ap.available;
  $("tg-ap").hidden = !ap.available;
  if (!ap.available) return;
  const online = ap.clients.filter((c) => c.online);
  for (const id of ["ap-switch", "ap-switch2"]) $(id).setAttribute("aria-checked", String(!!ap.active));
  $("ap-card").classList.toggle("off", !ap.active);
  $("ap-name").textContent = ap.active ? ap.ssid || "Punto de acceso" : "Punto de acceso";
  $("ap-sub").textContent = !ap.active ? "apagado"
    : `${online.length} ${online.length === 1 ? "cliente" : "clientes"}${ap.down_rate > 512 ? " · ↓ " + rate(ap.down_rate) : ""}`;

  // detail view
  $("ap-off").hidden = !!ap.active;
  $("ap-on").hidden = !ap.active;
  if (ap.active) $("net-ssid").textContent = ap.ssid || (apCfg && apCfg.ssid) || "—";
  const vpnUp = snap.phase === "connected";
  const nv = $("net-vpn");
  nv.classList.toggle("no", !vpnUp);
  nv.querySelector("span").textContent = vpnUp ? "los clientes salen por la VPN" : "sin VPN: los clientes salen directo";
  nv.hidden = !ap.active;
  if (!ap.active) return;
  $("ap-n").textContent = online.length;
  $("ap-down").textContent = "↓ " + bytes(ap.down).join(" ");
  $("ap-up").textContent = "↑ " + bytes(ap.up).join(" ");
  $("ap-rate").textContent = ap.down_rate + ap.up_rate > 512 ? `↓ ${rate(ap.down_rate)}\n↑ ${rate(ap.up_rate)}` : "";
  const max = Math.max(1, ...ap.clients.map((c) => c.down));
  $("ap-clients").replaceChildren(...(ap.clients.length ? ap.clients.map((c) => {
    const name = clientName(c);
    const ico = icon(PHONE.test(name + " " + c.host) ? "phone" : "laptop");
    if (!c.online) {
      return h("button", { class: "client gone", onclick: () => renameClient(c) }, ico, h("span", {}, name),
        h("span", { class: "r mono" }, `↓ ${bytes(c.down).join(" ")} · hace ${ago(c.gone_secs)}`));
    }
    return h("button", { class: "client", onclick: () => renameClient(c) },
      h("div", { class: "client-h" }, ico, h("span", { class: "name" }, name), signalBars(c.signal, c.online)),
      h("div", { class: "bar" }, h("div", { style: `width:${Math.max(2, Math.round((c.down / max) * 100))}%` })),
      h("div", { class: "client-f mono" },
        h("span", { class: "down" }, "↓ " + bytes(c.down).join(" ")),
        h("span", { class: "upl" }, "↑ " + bytes(c.up).join(" ")),
        c.ip ? h("span", {}, c.ip) : null,
        h("span", { class: "r" }, ago(c.connected_secs))));
  }) : [h("div", { class: "empty" }, "Nadie conectado todavía")]));
}

async function apSet(on) {
  for (const id of ["ap-switch", "ap-switch2", "ap-on-big"]) $(id).disabled = true;
  try { ap = await invoke("ap_set", { on }); renderAp(); }
  catch (e) { if (String(e) === "NOCONFIG") { openView("ap"); editNetwork(true); } else toast(String(e)); }
  finally { for (const id of ["ap-switch", "ap-switch2", "ap-on-big"]) $(id).disabled = false; }
}
$("ap-switch").onclick = () => apSet(!ap.active);
$("ap-switch2").onclick = () => apSet(!ap.active);
$("ap-on-big").onclick = () => apSet(true);
$("ap-open").onclick = () => openView("ap");

async function loadApConfig() {
  apCfg = await invoke("ap_config");
  showPw = false;
  renderNet();
  renderAp();
}
function renderNet() {
  const c = apCfg || {};
  if (!ap.active) $("net-ssid").textContent = c.configured ? c.ssid : "Sin configurar";
  $("net-band").textContent = c.band || "";
  $("net-pw").textContent = !c.configured ? "—" : showPw ? (c.password || "(no se pudo leer)") : "••••••••";
  $("net-eye").hidden = !c.configured;
}
$("net-eye").onclick = () => { showPw = !showPw; renderNet(); };
$("net-edit").onclick = () => editNetwork(false);

function editNetwork(creating) {
  const c = apCfg || {};
  const ssid = h("input", { value: c.ssid || "", maxlength: 32, spellcheck: "false" });
  const pw = h("input", { value: c.password || "", maxlength: 63, autocomplete: "off", spellcheck: "false" });
  const save = async () => {
    try {
      ap = await call("ap_save", { ssid: ssid.value.trim(), password: pw.value });
      closeSheet();
      await loadApConfig();
      toast(c.configured ? "Guardado" : "Punto de acceso creado y encendido");
    } catch {}
  };
  openSheet(
    h("h2", {}, icon("wifi", "ap-ic"), c.configured ? "Red Wi-Fi" : "Crear punto de acceso"),
    h("div", { class: "form" }, field("nombre de la red", ssid), field("clave (8 caracteres o más)", pw)),
    creating && !c.configured ? h("div", { class: "note" }, "Se crea en NetworkManager y se enciende.") : null,
    h("div", { class: "row" },
      h("button", { class: "btn ghost", onclick: closeSheet }, "Cancelar"),
      h("button", { class: "btn primary ap-btn", style: "flex:1;width:auto", onclick: save }, c.configured ? "Guardar" : "Crear")),
  );
}

function renameClient(c) {
  const name = h("input", { value: (data.client_names || {})[c.mac] || "", placeholder: c.host || c.mac, maxlength: 40 });
  const save = async () => { try { applyView(await call("rename_client", { mac: c.mac, name: name.value })); closeSheet(); } catch {} };
  openSheet(
    h("h2", {}, icon(PHONE.test(clientName(c)) ? "phone" : "laptop"), clientName(c)),
    h("div", { class: "note mono" }, [c.host, c.ip, c.mac].filter(Boolean).join(" · ")),
    h("div", { class: "form" }, field("nombre", name)),
    h("div", { class: "row" },
      h("button", { class: "btn ghost", onclick: closeSheet }, "Cancelar"),
      h("button", { class: "btn primary", onclick: save }, "Guardar")),
  );
}

// ---------- events ----------
listen("vpn", (e) => {
  const prev = snap.phase;
  snap = e.payload;
  renderSnap();
  if (!$("v-ap").hidden) renderAp();
  renderSplit();
  if (prev !== snap.phase) {
    tick();
    // phase changed: other openvpn processes / install state may have changed too
    invoke("get_state").then((v) => { sys = { installed: v.installed, outdated: v.outdated, others: v.others }; renderStrip(); });
  }
});
listen("log", (e) => appendLog(e.payload));
listen("ap", (e) => { ap = e.payload; renderAp(); });
listen("toast", (e) => toast(String(e.payload)));
listen("ap-setup", () => { openView("ap"); editNetwork(true); });
listen("data", (e) => { data = e.payload; renderChips(); renderSettings(); renderAp(); renderSplit(); });

// ---------- split tunnel ----------
const isNet = (t) => /^\d+\.\d+\.\d+\.\d+(\/\d+)?$/.test(t);
function renderSplit() {
  const s = data.settings || {};
  const list = s.split || [];
  const v = snap.split || {};
  const n = list.length + (s.split_private ? 1 : 0);
  $("split-sum").textContent = [list[0] && (list.length > 1 ? `${list[0]} +${list.length - 1}` : list[0]), s.split_private && "privadas"].filter(Boolean).join(" · ");
  const up = $("sp-up");
  const live = snap.phase === "connected" || snap.phase === "reconnecting" || snap.phase === "connecting";
  up.classList.toggle("off", !v.mode);
  up.classList.toggle("err", !!v.error);
  if (v.mode) {
    $("sp-link").textContent = v.dev + (v.dns ? " · DNS " + v.dns.split(" ")[0] : "");
    $("sp-now").textContent = v.error ? v.error
      : v.mode === "basic" ? `${v.ips} IPs desviadas · sin systemd-resolved: sin subdominios`
      : `${v.ips} IPs desviadas ahora`;
  } else {
    $("sp-link").textContent = live && n ? "aplicando…" : "Se aplica al conectar";
    $("sp-now").textContent = n ? "" : "todo va por la VPN";
  }
  $("sp-list").replaceChildren(...(list.length ? list.map((t) => {
    const net = isNet(t);
    const c = (v.per || {})[t];
    const meta = net ? (t.includes("/") ? "rango" : "IP") : "y subdominios" + (v.mode ? ` · ${c || 0} IPs` : "");
    return h("div", { class: "card" },
      icon(net ? "range" : "globe", "sp-ic"),
      h("div", { class: "card-main" }, h("span", { class: "card-name sp-name" }, t), h("span", { class: "card-meta mono" }, meta)),
      h("button", { class: "icon-btn", "aria-label": "Quitar " + t, onclick: async () => applyView(await call("split_remove", { text: t })) }, icon("trash")));
  }) : [h("div", { class: "empty" }, "Nada todavía: todo va por la VPN")]));
  $("s-priv").checked = !!s.split_private;
}
$("b-split").onclick = () => openView("split");
$("sp-in").oninput = () => $("sp-in").classList.remove("bad");
$("sp-form").onsubmit = async (e) => {
  e.preventDefault();
  const t = $("sp-in").value.trim();
  if (!t) return;
  try { applyView(await call("split_add", { text: t })); $("sp-in").value = ""; }
  catch { $("sp-in").classList.add("bad"); }
};
$("s-priv").onchange = async (e) => applyView(await call("split_private", { on: e.target.checked }));

invoke("get_state").then(applyView);
