# OpenVPN GUI

Cross-platform OpenVPN client with GUI built in Go + Fyne.

## Features

- Import `.ovpn` / `.conf` profiles
- Auto-detects credentials (`auth-user-pass`) and proxy (`http-proxy`) from the config file
- Multiple VPN profiles — switch without restarting
- Multiple proxy configurations (NTLM, Basic, none) — switch on the fly
- Real-time traffic stats (RX/TX rate and totals)
- Real-time connection log
- Connection timer
- System tray icon (green shield = connected, grey = disconnected)
- Minimizes to tray on close — VPN stays connected in background
- Automatic DNS update on connect (`1.1.1.1`, `8.8.8.8`) and restore on disconnect
- NTLM proxy support via OpenSSL legacy provider (MD4)
- Profiles and proxies saved per-user in `~/.config/openvpn-gui/data.json`

## Requirements

- Linux (x86_64) — tested on Ubuntu 22.04/24.04, Linux Mint 21
- `openvpn` installed (`sudo apt install openvpn`)
- `pkexec` / polkit installed (comes with most desktop distros)

## Installation

1. Download the binary and make it executable:

```bash
chmod +x openvpn-gui
```

2. Run it:

```bash
./openvpn-gui
```

The app will ask for your password on first launch to set up privileges for OpenVPN.

## First-time setup

On first run, go to **Profiles** tab and click **"⚙ Setup privilegios (una vez)"**.  
This installs a polkit policy so OpenVPN can run as root without asking for a password every time. You only need to do this once per machine.

## Usage

### Adding a profile

1. Go to **Profiles** tab → **Add**
2. Enter a name
3. Click **Import .ovpn file...** and select your `.ovpn` or `.conf` file
4. If the file references a credentials file (e.g. `pass.txt` in the same folder), it will be auto-detected
5. You can manually enter username/password if not auto-detected
6. Optionally assign a default proxy
7. Click **Save**

### Adding a proxy

1. Go to **Proxies** tab → **Add**
2. Enter name, host, port, auth type (none / basic / ntlm), username, password
3. Click **Save**

### Connecting

1. Go to **Home** tab
2. Select a profile and optionally a proxy
3. Click **Connect**

The connection log shows OpenVPN output in real time.

## Building from source

### Dependencies (Linux)

```bash
sudo apt install golang git libgl1-mesa-dev xorg-dev libxinerama-dev \
  libxcursor-dev libxi-dev libxxf86vm-dev
```

### Build

```bash
git clone <repo>
cd openvpn-gui
go mod tidy
go build -ldflags="-s -w" -o openvpn-gui .
```

### Compress (optional)

```bash
sudo apt install upx-ucl
upx --best openvpn-gui
```

## Data storage

All data is stored in `~/.config/openvpn-gui/data.json` (permissions `0600`).  
Passwords are stored in plaintext — keep the file private.

## Troubleshooting

**App doesn't open after entering password**  
Make sure `DISPLAY` and `XAUTHORITY` are set. Run from a terminal, not a remote SSH session without X forwarding.

**"Network is unreachable" in log but still connects**  
This is an IPv6 warning and can be ignored if IPv4 connection completes successfully.

**NTLM proxy errors (MD4 unsupported)**  
The app automatically sets `OPENSSL_CONF` to enable the legacy provider. If it still fails, check that your `.ovpn` file contains `providers legacy default`.

**Profiles not saving**  
Check that `~/.config/openvpn-gui/` exists and is writable by your user.
# openvpn-gui
