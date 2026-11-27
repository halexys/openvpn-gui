#!/bin/sh
# Instala OpenVPN GUI desde la última versión publicada en GitHub.
#   curl -fsSL https://raw.githubusercontent.com/halexys/openvpn-gui/main/install.sh | sh
# Pide la contraseña una vez (pkexec): copia el binario a /usr/local/bin y añade la regla polkit
# para conectar sin volver a pedirla. Arranca con la sesión, en la bandeja, sin conectarse sola.
set -eu
URL="https://github.com/halexys/openvpn-gui/releases/latest/download/openvpn-gui"

missing=""
command -v openvpn >/dev/null 2>&1 || missing="$missing openvpn"
ldconfig -p 2>/dev/null | grep -q libwebkit2gtk-4.1 || missing="$missing libwebkit2gtk-4.1-0"
if [ -n "$missing" ]; then
    echo "Faltan paquetes:$missing"
    echo "Instálalos con:  sudo apt install$missing"
    exit 1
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
