package vpn

import (
	"fmt"
	"math/rand"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"sync"
	"time"

	"openvpn-gui/internal/storage"
)

// Manager handles the OpenVPN process lifecycle.
type Manager struct {
	mu          sync.Mutex
	cmd         *vpnProcess
	mgmt        *ManagementClient
	Events      chan VPNEvent   // internal source — do not read directly; use Subscribe()
	subscribers []chan VPNEvent
	connected   bool
	tempFiles   []string
	DNSServers  []string
}

// Subscribe returns a channel that receives all VPN events.
// Call this instead of reading Manager.Events directly.
func (m *Manager) Subscribe() chan VPNEvent {
	ch := make(chan VPNEvent, 64)
	m.mu.Lock()
	m.subscribers = append(m.subscribers, ch)
	m.mu.Unlock()
	return ch
}

// broadcast fans out a single event to all subscribers.
func (m *Manager) broadcast(ev VPNEvent) {
	m.mu.Lock()
	subs := make([]chan VPNEvent, len(m.subscribers))
	copy(subs, m.subscribers)
	m.mu.Unlock()
	for _, ch := range subs {
		select {
		case ch <- ev:
		default:
		}
	}
}

// startBroadcast reads from the internal Events channel and fans out.
func (m *Manager) startBroadcast() {
	go func() {
		for ev := range m.Events {
			m.broadcast(ev)
		}
	}()
}

type vpnProcess struct {
	cmd *exec.Cmd
}

// NewManager creates a Manager with an event channel.
func NewManager() *Manager {
	m := &Manager{
		Events:     make(chan VPNEvent, 128),
		DNSServers: []string{"1.1.1.1", "8.8.8.8"},
	}
	m.startBroadcast()
	return m
}

// IsConnected returns true if OpenVPN is currently running.
func (m *Manager) IsConnected() bool {
	m.mu.Lock()
	defer m.mu.Unlock()
	return m.connected
}

// killLingeringOpenVPN kills any openvpn processes left from previous runs.
func killLingeringOpenVPN() {
	_ = exec.Command("pkill", "-x", "openvpn").Run()
	// Give interfaces time to clean up
	time.Sleep(500 * time.Millisecond)
}

// Connect starts OpenVPN with the given profile and optional proxy.
func (m *Manager) Connect(profile storage.Profile, proxy *storage.ProxyConfig) error {
	m.mu.Lock()
	defer m.mu.Unlock()

	if m.connected {
		return fmt.Errorf("already connected")
	}

	// Kill any leftover openvpn processes (e.g. from a crashed previous session)
	killLingeringOpenVPN()

	binary, err := findOpenVPN()
	if err != nil {
		return err
	}

	port, err := freePort()
	if err != nil {
		return fmt.Errorf("no free port for management: %w", err)
	}

	// Build config content
	cfg := profile.OvpnContent

	// Write auth file if credentials present
	var authFile string
	if profile.Username != "" {
		authFile, err = writeTempFile("vpn-auth-*.txt", profile.Username+"\n"+profile.Password+"\n")
		if err != nil {
			return err
		}
		m.tempFiles = append(m.tempFiles, authFile)
		cfg += "\nauth-user-pass " + authFile + "\n"
	}

	// Inject proxy if provided
	if proxy != nil && proxy.Host != "" {
		switch strings.ToLower(proxy.AuthType) {
		case "ntlm", "basic":
			proxyAuthFile, ferr := writeTempFile("vpn-proxy-auth-*.txt",
				proxy.Username+"\n"+proxy.Password+"\n")
			if ferr != nil {
				return ferr
			}
			m.tempFiles = append(m.tempFiles, proxyAuthFile)
			cfg += fmt.Sprintf("\nhttp-proxy %s %s %s %s\n",
				proxy.Host, proxy.Port, proxyAuthFile, proxy.AuthType)
		default:
			cfg += fmt.Sprintf("\nhttp-proxy %s %s\n", proxy.Host, proxy.Port)
		}
	}

	// DNS up/down scripts (Linux and macOS only — openvpn runs as root so scripts have permission)
	if runtime.GOOS == "linux" || runtime.GOOS == "darwin" {
		upScript, downScript, dnsErr := m.writeDNSScripts()
		if dnsErr == nil {
			m.tempFiles = append(m.tempFiles, upScript, downScript)
			// Remove any existing up/down directives from user config to avoid conflicts
			cfg = removeDirective(cfg, "up ")
			cfg = removeDirective(cfg, "down ")
			cfg = removeDirective(cfg, "script-security")
			cfg += fmt.Sprintf("\nscript-security 2\nup %s\ndown %s\n", upScript, downScript)
		}
	}

	cfgFile, err := writeTempFile("vpn-config-*.ovpn", cfg)
	if err != nil {
		return err
	}
	m.tempFiles = append(m.tempFiles, cfgFile)

	ovpnArgs := []string{
		"--config", cfgFile,
		"--management", "127.0.0.1", fmt.Sprintf("%d", port),
	}

	// Write a wrapper script that sets OPENSSL_CONF (for NTLM/MD4) and execs openvpn.
	// We use pkexec to run it as root — polkit policy allows this without password prompt.
	sslConf, confErr := writeLegacyOpenSSLConf()
	if confErr == nil {
		m.tempFiles = append(m.tempFiles, sslConf)
	}
	wrapper, wrapErr := writeWrapperScript(binary, sslConf, ovpnArgs)
	if wrapErr != nil {
		return fmt.Errorf("wrapper script: %w", wrapErr)
	}
	m.tempFiles = append(m.tempFiles, wrapper)

	var cmd *exec.Cmd
	if os.Getuid() == 0 {
		cmd = exec.Command(wrapper)
	} else {
		// Use pkexec — polkit policy (installed via Setup) allows without password
		if pkexec, err := exec.LookPath("pkexec"); err == nil {
			cmd = exec.Command(pkexec, wrapper)
		} else {
			cmd = exec.Command("sudo", wrapper)
		}
	}
	cmd.SysProcAttr = sysProcAttr()

	// Pipe stderr so we capture openvpn error output
	stderr, _ := cmd.StderrPipe()
	stdout, _ := cmd.StdoutPipe()

	m.Events <- VPNEvent{Type: EventLog, LogMessage: "Running: " + strings.Join(cmd.Args, " ")}

	if err := cmd.Start(); err != nil {
		m.cleanTempFiles()
		return fmt.Errorf("start openvpn: %w", err)
	}

	// Stream stdout and stderr to event log
	streamOutput := func(r interface{ Read([]byte) (int, error) }, label string) {
		buf := make([]byte, 4096)
		for {
			n, err := r.Read(buf)
			if n > 0 {
				lines := strings.Split(strings.TrimRight(string(buf[:n]), "\n"), "\n")
				for _, l := range lines {
					if l == "" {
						continue
					}
					select {
					case m.Events <- VPNEvent{Type: EventLog, LogMessage: label + l}:
					default:
					}
				}
			}
			if err != nil {
				return
			}
		}
	}
	go streamOutput(stdout, "")
	go streamOutput(stderr, "[err] ")

	m.cmd = &vpnProcess{cmd: cmd}
	m.connected = true

	// Connect management interface
	mgmt := NewManagementClient(port)
	m.mgmt = mgmt
	go func() {
		if err := mgmt.Connect(); err != nil {
			select {
			case m.Events <- VPNEvent{Type: EventLog, LogMessage: "management: " + err.Error()}:
			default:
			}
			return
		}
		// Forward events
		for ev := range mgmt.Events {
			select {
			case m.Events <- ev:
			default:
			}
		}
	}()

	// Watch process exit
	go func() {
		waitErr := cmd.Wait()
		exitMsg := "process exited"
		if waitErr != nil {
			exitMsg = "process exited: " + waitErr.Error()
		}
		m.mu.Lock()
		m.connected = false
		m.cleanTempFiles()
		m.mu.Unlock()
		select {
		case m.Events <- VPNEvent{Type: EventLog, LogMessage: exitMsg}:
		default:
		}
		select {
		case m.Events <- VPNEvent{Type: EventState, State: "EXITING", Description: exitMsg}:
		default:
		}
	}()

	return nil
}

// Disconnect stops the VPN.
func (m *Manager) Disconnect() {
	m.mu.Lock()
	mgmt := m.mgmt
	cmd := m.cmd
	m.connected = false
	m.mu.Unlock()

	if mgmt != nil {
		mgmt.Disconnect()
	}
	// Always kill the process directly to ensure it stops
	if cmd != nil && cmd.cmd.Process != nil {
		_ = cmd.cmd.Process.Kill()
	}
	// Kill any lingering openvpn processes as a safety net
	_ = exec.Command("pkill", "-x", "openvpn").Run()
	m.cleanTempFiles()
}

func (m *Manager) cleanTempFiles() {
	for _, f := range m.tempFiles {
		_ = os.Remove(f)
	}
	m.tempFiles = nil
}

// writeTempFile creates a temp file with the given content.
func writeTempFile(pattern, content string) (string, error) {
	f, err := os.CreateTemp(os.TempDir(), pattern)
	if err != nil {
		return "", err
	}
	defer f.Close()
	if _, err := f.WriteString(content); err != nil {
		return "", err
	}
	return f.Name(), nil
}

// freePort picks a random free TCP port.
func freePort() (int, error) {
	rand.Seed(time.Now().UnixNano())
	for i := 0; i < 10; i++ {
		port := 10000 + rand.Intn(50000)
		l, err := net.Listen("tcp", fmt.Sprintf("127.0.0.1:%d", port))
		if err == nil {
			l.Close()
			return port, nil
		}
	}
	return 0, fmt.Errorf("could not find free port")
}

// writeWrapperScript creates a shell script that sets OPENSSL_CONF then execs openvpn.
// This is needed because sudo strips environment variables.
func writeWrapperScript(binary, sslConf string, args []string) (string, error) {
	var sb strings.Builder
	sb.WriteString("#!/bin/sh\n")
	if sslConf != "" {
		sb.WriteString("export OPENSSL_CONF=" + sslConf + "\n")
	}
	sb.WriteString("exec " + binary)
	for _, a := range args {
		// Quote each argument to handle spaces/special chars in paths
		sb.WriteString(" '" + strings.ReplaceAll(a, "'", "'\\''") + "'")
	}
	sb.WriteString("\n")

	path, err := writeTempFile("vpn-run-*.sh", sb.String())
	if err != nil {
		return "", err
	}
	return path, os.Chmod(path, 0755)
}


// InstallPolkitPolicy installs a polkit policy that allows running openvpn wrapper
// scripts from /tmp without a password prompt. Requires pkexec to run as root.
func InstallPolkitPolicy() error {
	ovpnPath, err := exec.LookPath("openvpn")
	if err != nil {
		ovpnPath = "/usr/sbin/openvpn"
	}

	policy := `<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE policyconfig PUBLIC "-//freedesktop//DTD PolicyKit Policy Configuration 1.0//EN"
  "http://www.freedesktop.org/standards/PolicyKit/1/policyconfig.dtd">
<policyconfig>
  <action id="com.openvpn-gui.run">
    <description>Run OpenVPN</description>
    <message>Run OpenVPN tunnel</message>
    <defaults>
      <allow_any>auth_admin</allow_any>
      <allow_inactive>auth_admin</allow_inactive>
      <allow_active>yes</allow_active>
    </defaults>
    <annotate key="org.freedesktop.policykit.exec.path">` + ovpnPath + `</annotate>
    <annotate key="org.freedesktop.policykit.exec.allow_gui">true</annotate>
  </action>
</policyconfig>
`
	// Write policy file via pkexec sh
	script := "cat > /usr/share/polkit-1/actions/com.openvpn-gui.policy << 'POLICYEOF'\n" + policy + "POLICYEOF\n"
	tmp, err := writeTempFile("install-policy-*.sh", script)
	if err != nil {
		return err
	}
	defer os.Remove(tmp)
	_ = os.Chmod(tmp, 0755)

	out, err := exec.Command("pkexec", "sh", tmp).CombinedOutput()
	if err != nil {
		return fmt.Errorf("%s: %s", err, out)
	}

	// Also add sudoers rule as fallback
	rule := fmt.Sprintf("ALL ALL=(ALL) NOPASSWD: %s\n", ovpnPath)
	tmp2, err := writeTempFile("install-sudoers-*.sh", "echo '"+strings.ReplaceAll(rule, "'", "'\\''")+"' > /etc/sudoers.d/openvpn-gui && chmod 440 /etc/sudoers.d/openvpn-gui\n")
	if err == nil {
		defer os.Remove(tmp2)
		_ = os.Chmod(tmp2, 0755)
		_ = exec.Command("pkexec", "sh", tmp2).Run()
	}
	return nil
}

// writeLegacyOpenSSLConf writes a temp openssl.cnf that enables the legacy provider,
// required for NTLM proxy auth (which uses MD4, disabled by default in OpenSSL 3.0+).
func writeLegacyOpenSSLConf() (string, error) {
	content := `openssl_conf = openssl_init

[openssl_init]
providers = provider_sect

[provider_sect]
default = default_sect
legacy = legacy_sect

[default_sect]
activate = 1

[legacy_sect]
activate = 1
`
	return writeTempFile("vpn-openssl-*.cnf", content)
}

// writeDNSScripts writes up/down shell scripts that update /etc/resolv.conf.
// openvpn runs as root so the scripts have permission to write to /etc/resolv.conf.
func (m *Manager) writeDNSScripts() (upPath, downPath string, err error) {
	// Build nameserver lines
	var nsLines string
	for _, ns := range m.DNSServers {
		nsLines += "nameserver " + ns + "\n"
	}

	upContent := `#!/bin/sh
# backup current resolv.conf (handle symlink on systemd systems)
REAL=$(readlink -f /etc/resolv.conf 2>/dev/null || echo /etc/resolv.conf)
cp "$REAL" /tmp/resolv-conf-vpn-backup.conf 2>/dev/null || true
# write new DNS (prepend VPN nameservers, keep original as fallback)
printf '` + nsLines + `' > /etc/resolv.conf
grep '^nameserver' /tmp/resolv-conf-vpn-backup.conf >> /etc/resolv.conf 2>/dev/null || true
`

	downContent := `#!/bin/sh
if [ -f /tmp/resolv-conf-vpn-backup.conf ]; then
    cp /tmp/resolv-conf-vpn-backup.conf /etc/resolv.conf
    rm /tmp/resolv-conf-vpn-backup.conf
fi
`

	upPath, err = writeTempFile("vpn-up-*.sh", upContent)
	if err != nil {
		return
	}
	if err = os.Chmod(upPath, 0755); err != nil {
		return
	}

	downPath, err = writeTempFile("vpn-down-*.sh", downContent)
	if err != nil {
		return
	}
	err = os.Chmod(downPath, 0755)
	return
}

// removeDirective strips lines starting with the given prefix from an ovpn config.
func removeDirective(cfg, prefix string) string {
	lines := strings.Split(cfg, "\n")
	out := make([]string, 0, len(lines))
	for _, l := range lines {
		trimmed := strings.TrimSpace(l)
		if !strings.HasPrefix(trimmed, prefix) {
			out = append(out, l)
		}
	}
	return strings.Join(out, "\n")
}

// buildPrivilegedCmd wraps the openvpn command with privilege escalation as needed.
//   - Linux:   pkexec (graphical polkit prompt)
//   - macOS:   osascript admin shell (graphical prompt)
//   - Windows: expects the app is already running as Administrator
//   - Already root (os.Getuid()==0): run directly
func buildPrivilegedCmd(binary string, args []string) *exec.Cmd {
	// Already root — run directly
	if os.Getuid() == 0 {
		return exec.Command(binary, args...)
	}

	switch runtime.GOOS {
	case "linux":
		// Prefer sudo -n (non-interactive, works when NOPASSWD sudoers rule is set)
		if sudo, err := exec.LookPath("sudo"); err == nil {
			return exec.Command(sudo, append([]string{"-n", binary}, args...)...)
		}
		// Fallback: pkexec (graphical polkit prompt)
		if pkexec, err := exec.LookPath("pkexec"); err == nil {
			return exec.Command(pkexec, append([]string{binary}, args...)...)
		}
		return exec.Command(binary, args...)

	case "darwin":
		// Build a quoted shell command for osascript
		quoted := binary
		for _, a := range args {
			quoted += " " + "\"" + strings.ReplaceAll(a, "\"", "\\\"") + "\""
		}
		script := fmt.Sprintf(`do shell script "%s" with administrator privileges`,
			strings.ReplaceAll(quoted, "\"", "\\\""))
		return exec.Command("osascript", "-e", script)

	default:
		// Windows: app must be launched as Administrator
		return exec.Command(binary, args...)
	}
}

// findOpenVPN locates the openvpn binary.
func findOpenVPN() (string, error) {
	// Try PATH first
	if path, err := exec.LookPath("openvpn"); err == nil {
		return path, nil
	}

	var candidates []string
	switch runtime.GOOS {
	case "windows":
		candidates = []string{
			`C:\Program Files\OpenVPN\bin\openvpn.exe`,
			`C:\Program Files (x86)\OpenVPN\bin\openvpn.exe`,
		}
	case "darwin":
		candidates = []string{
			"/usr/local/sbin/openvpn",
			"/opt/homebrew/sbin/openvpn",
			"/usr/sbin/openvpn",
		}
	default: // linux
		candidates = []string{
			"/usr/sbin/openvpn",
			"/usr/bin/openvpn",
			"/usr/local/sbin/openvpn",
		}
	}

	for _, c := range candidates {
		if _, err := os.Stat(c); err == nil {
			return filepath.Clean(c), nil
		}
	}

	return "", fmt.Errorf("openvpn binary not found; install OpenVPN and ensure it is in PATH")
}
