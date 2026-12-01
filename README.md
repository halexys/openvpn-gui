# OpenVPN GUI

Cliente OpenVPN para Linux con perfiles, proxies HTTP (Basic / NTLM) y bandeja.
Tauri 2 + Rust: **un único ejecutable**. Usa el `openvpn` del sistema (no se empaqueta).

## Instalar

```sh
curl -fsSL https://raw.githubusercontent.com/halexys/openvpn-gui/main/install.sh | sh
```

Descarga el binario de la última versión, pide la contraseña una vez y lo deja en el menú de
aplicaciones. Arranca con la sesión, oculto en la bandeja, **sin conectarse solo** (eso se activa en
Ajustes → "Conectar al iniciar"). También puedes bajar el binario a mano desde
[Releases](https://github.com/halexys/openvpn-gui/releases/latest) y ejecutarlo.

## Requisitos

- `openvpn` ≥ 2.6 (probado con 2.7)
- polkit (`pkexec`), WebKitGTK 4.1 y libayatana-appindicator (bandeja)
- Punto de acceso (opcional): NetworkManager y `dnsmasq`

| Distro | Paquetes |
|---|---|
| Arch | `sudo pacman -S --needed openvpn webkit2gtk-4.1 libayatana-appindicator polkit dnsmasq` |
| Ubuntu / Debian | `sudo apt install openvpn libwebkit2gtk-4.1-0 libayatana-appindicator3-1` (dnsmasq-base ya viene) |
| Fedora | `sudo dnf install openvpn webkit2gtk4.1 libayatana-appindicator-gtk3 dnsmasq` |

## Uso

1. Ejecuta `openvpn-gui`.
2. Ajustes → **+ .ovpn**: importa el perfil. Credenciales (`auth-user-pass fichero`), proxy
   (`http-proxy`) y ficheros externos (`ca`, `cert`, `key`, `tls-auth`…) se leen y se guardan
   dentro del perfil.
3. Toca el anillo para conectar o cortar. Perfil y proxy se cambian desde los botones de abajo
   o desde el menú de la bandeja; si hay túnel, reconecta con la nueva selección.
4. **Conectar sin contraseña** (una vez): instala el binario en `/usr/local/bin` y una regla de
   polkit; a partir de ahí conectar no pide contraseña.

### Punto de acceso

Si hay NetworkManager y tarjeta Wi-Fi, aparece una tarjeta en la pantalla principal y una
entrada en la bandeja para encender o apagar el punto de acceso. Si no existe ninguno, la
app lo crea (nombre de red y clave). La vista de detalle muestra los clientes conectados
con su nombre (el que mandan por DHCP, o el que les pongas), IP, señal, tiempo y lo que
han bajado y subido desde que se encendió. Opcional en Ajustes: **Punto de acceso con la
VPN** lo enciende al conectar y lo apaga al cortar (solo si lo encendió la app).

Los clientes y sus bytes se leen del kernel (nl80211) sin root ni `iw`; encender, apagar y
cambiar la red pasa por `nmcli`.

Datos en `~/.config/openvpn-gui/data.json` (0600; mismo formato que la versión Go).

## Por la red local (split tunnel)

En **Ajustes → Por la red local** se apuntan dominios (`example.com`, incluye subdominios) y rangos (`203.0.113.0/24`) que no deben pasar por la VPN, más un interruptor para las redes privadas (10/8, 172.16/12, 192.168/16).

- Los dominios se preguntan al DNS de la red local (la conexión que tenía la ruta por defecto antes de la VPN, p. ej. `eno1`) y el resto al de la VPN. Funciona también para direcciones públicas que solo se alcanzan desde la red interna.
- Cada IP que devuelve el DNS local para esos dominios recibe una ruta directa por esa conexión. Las IPs aprendidas se recuerdan para la siguiente vez.
- Se aplica al momento si la VPN está conectada y se deshace al desconectar (vive en el helper, como el túnel). Vale también para los clientes del punto de acceso.
- Necesita **systemd-resolved** para el DNS por dominio y los subdominios. Sin él, solo se desvían las IPs que el DNS local da para el dominio y para `www.` (se vuelve a consultar cada 5 minutos).
- Una página que abras por primera vez en un subdominio nuevo puede fallar una vez si conecta antes de que se ponga la ruta. Si pasa, recárgala.

## Cómo funciona

- La interfaz corre como tu usuario, nunca como root.
- Para conectar lanza `pkexec openvpn-gui --helper` (el mismo ejecutable). El helper arranca
  openvpn con la interfaz de gestión en un socket de `/run/openvpn-gui/<pid>/` (solo root) y
  la reenvía por su stdin/stdout.
- Esa tubería es el salvavidas: si la interfaz se cierra, se cuelga o la matan, el helper
  corta openvpn (SIGTERM por gestión → SIGTERM → SIGKILL) y borra sus ficheros. openvpn
  además tiene `PDEATHSIG`: si muere el helper, muere openvpn. No quedan procesos huérfanos.
- Usuarios y claves (VPN y proxy) se entregan por la interfaz de gestión
  (`--management-query-passwords`); nunca se escriben en disco.
- NTLM usa `providers legacy default` (MD4 en OpenSSL 3); `ntlm` = NTLMv2 en OpenVPN ≥ 2.6.
- DNS: el script `dns-updown` de OpenVPN con systemd-resolved; se retira solo al caer el túnel.
- El helper descarta del `.ovpn` toda directiva que ejecute programas, cargue librerías o
  escriba ficheros (`up`, `down`, `plugin`, `script-security`, `management*`…), porque corre
  como root sin contraseña.
- Instancia única (socket en `$XDG_RUNTIME_DIR`); log limitado a 500 líneas.

## Compilar

```bash
cargo build --release      # target/release/openvpn-gui
cargo test --release
```

## Línea de comandos

| | |
|---|---|
| `openvpn-gui --tray` | arranca oculto en la bandeja |
| `openvpn-gui --setup` | (root) instala binario + regla polkit |
| `openvpn-gui --helper` | (root) uso interno |
| `openvpn-gui --kill-openvpn PID` | (root) cierra un openvpn suelto |

Desinstalar: `sudo rm /usr/local/bin/openvpn-gui /usr/share/polkit-1/actions/dev.halexys.openvpn-gui.policy ~/.local/share/applications/openvpn-gui.desktop`
