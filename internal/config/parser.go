package config

import (
	"bufio"
	"os"
	"path/filepath"
	"strings"
)

// ParsedConfig holds data extracted from a .ovpn file.
type ParsedConfig struct {
	// Stripped content: original with auth-user-pass and http-proxy lines removed.
	StrippedContent string
	// Credentials found via auth-user-pass file reference.
	Username string
	Password string
	// Proxy found via http-proxy directive.
	ProxyHost     string
	ProxyPort     string
	ProxyAuthType string // "ntlm", "basic", ""
	ProxyUsername string
	ProxyPassword string
}

// ParseOvpn parses raw .ovpn content, extracting credentials and proxy config.
// baseDir is used to resolve relative file paths (e.g. pass.txt next to the .ovpn file).
// Pass "" if no base directory is available.
func ParseOvpn(content, baseDir string) ParsedConfig {
	var result ParsedConfig
	var kept []string

	scanner := bufio.NewScanner(strings.NewReader(content))
	for scanner.Scan() {
		line := scanner.Text()
		trimmed := strings.TrimSpace(line)

		if strings.HasPrefix(trimmed, "auth-user-pass") {
			fields := strings.Fields(trimmed)
			if len(fields) >= 2 {
				// Try absolute path first, then relative to baseDir
				credPath := fields[1]
				user, pass, err := readCredFile(credPath)
				if err != nil && baseDir != "" {
					user, pass, err = readCredFile(filepath.Join(baseDir, credPath))
				}
				if err == nil {
					result.Username = user
					result.Password = pass
				}
			}
			// Strip — we inject credentials via temp file at connect time
			continue
		}

		if strings.HasPrefix(trimmed, "http-proxy") {
			fields := strings.Fields(trimmed)
			// http-proxy host port [auth-file] [auth-type]
			if len(fields) >= 3 {
				result.ProxyHost = fields[1]
				result.ProxyPort = fields[2]
			}
			if len(fields) >= 5 {
				result.ProxyAuthType = strings.ToLower(fields[4])
				credPath := fields[3]
				user, pass, err := readCredFile(credPath)
				if err != nil && baseDir != "" {
					user, pass, err = readCredFile(filepath.Join(baseDir, credPath))
				}
				if err == nil {
					result.ProxyUsername = user
					result.ProxyPassword = pass
				}
			}
			// Strip — injected at connect time
			continue
		}

		kept = append(kept, line)
	}

	result.StrippedContent = strings.Join(kept, "\n")
	return result
}

// readCredFile reads a two-line credentials file: first line username, second password.
func readCredFile(path string) (string, string, error) {
	data, err := os.ReadFile(path)
	if err != nil {
		return "", "", err
	}
	lines := strings.SplitN(strings.TrimSpace(string(data)), "\n", 2)
	if len(lines) == 0 {
		return "", "", nil
	}
	user := strings.TrimSpace(lines[0])
	pass := ""
	if len(lines) >= 2 {
		pass = strings.TrimSpace(lines[1])
	}
	return user, pass, nil
}
