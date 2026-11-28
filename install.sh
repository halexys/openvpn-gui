#!/bin/sh
# Instala OpenVPN GUI desde la última versión publicada en GitHub.
#   curl -fsSL https://raw.githubusercontent.com/halexys/openvpn-gui/main/install.sh | sh
# Pide la contraseña una vez (pkexec): copia el binario a /usr/local/bin y añade la regla polkit
# para conectar sin volver a pedirla. Arranca con la sesión, en la bandeja, sin conectarse sola.
set -eu
URL="https://github.com/halexys/openvpn-gui/releases/latest/download/openvpn-gui"

# package names differ per distro: pick the ones for this system
if command -v pacman >/dev/null 2>&1; then
    PM="sudo pacman -S --needed"; P_OVPN=openvpn; P_WEBKIT=webkit2gtk-4.1; P_TRAY=libayatana-appindicator; P_DNSMASQ=dnsmasq
elif command -v dnf >/dev/null 2>&1; then
    PM="sudo dnf install"; P_OVPN=openvpn; P_WEBKIT=webkit2gtk4.1; P_TRAY=libayatana-appindicator-gtk3; P_DNSMASQ=dnsmasq
else
    PM="sudo apt install"; P_OVPN=openvpn; P_WEBKIT=libwebkit2gtk-4.1-0; P_TRAY=libayatana-appindicator3-1; P_DNSMASQ=dnsmasq-base
fi

missing=""
command -v openvpn >/dev/null 2>&1 || [ -x /usr/sbin/openvpn ] || missing="$missing $P_OVPN"
ldconfig -p 2>/dev/null | grep -q libwebkit2gtk-4.1 || missing="$missing $P_WEBKIT"
ldconfig -p 2>/dev/null | grep -q libayatana-appindicator3 || missing="$missing $P_TRAY"
command -v pkexec >/dev/null 2>&1 || missing="$missing polkit"
if [ -n "$missing" ]; then
    echo "Faltan paquetes:$missing"
    echo "Instálalos con:  $PM$missing"
    exit 1
fi
# the access point (NetworkManager "shared" mode) needs dnsmasq; optional
if command -v nmcli >/dev/null 2>&1 && ! command -v dnsmasq >/dev/null 2>&1; then
    echo "Aviso: para el punto de acceso Wi-Fi hace falta dnsmasq ($PM $P_DNSMASQ)."
fi

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
echo "Descargando…"
curl -fL --progress-bar -o "$tmp/openvpn-gui" "$URL"
chmod +x "$tmp/openvpn-gui"
echo "Instalando (pide la contraseña)…"
pkexec "$tmp/openvpn-gui" --setup

# first start as the user writes the menu entry and the autostart entry
pkill -x openvpn-gui 2>/dev/null || true
setsid /usr/local/bin/openvpn-gui >/dev/null 2>&1 < /dev/null &
echo "Listo: OpenVPN GUI está en el menú de aplicaciones y arrancará al iniciar sesión."
