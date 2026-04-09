package storage

import (
	"encoding/json"
	"os"
	"os/user"
	"path/filepath"
)

type ProxyConfig struct {
	ID       string `json:"id"`
	Name     string `json:"name"`
	Host     string `json:"host"`
	Port     string `json:"port"`
	AuthType string `json:"auth_type"` // "ntlm", "basic", ""
	Username string `json:"username"`
	Password string `json:"password"`
}

type Profile struct {
	ID          string `json:"id"`
	Name        string `json:"name"`
	OvpnContent string `json:"ovpn_content"` // raw .ovpn with auth-user-pass and http-proxy stripped
	Username    string `json:"username"`
	Password    string `json:"password"`
	ProxyID     string `json:"proxy_id"`
}

type AppData struct {
	Profiles      []Profile     `json:"profiles"`
	Proxies       []ProxyConfig `json:"proxies"`
	LastProfileID string        `json:"last_profile_id"`
	LastProxyID   string        `json:"last_proxy_id"`
}

type Store struct {
	path string
	Data AppData
}

// realConfigDir returns the config dir of the actual logged-in user.
// Handles pkexec/sudo environments where HOME may point to root's home.
func realConfigDir() string {
	// pkexec sets PKEXEC_UID to the original user's UID
	if uidStr := os.Getenv("PKEXEC_UID"); uidStr != "" {
		if u, err := user.LookupId(uidStr); err == nil {
			return filepath.Join(u.HomeDir, ".config")
		}
	}
	// sudo sets SUDO_USER
	if sudoUser := os.Getenv("SUDO_USER"); sudoUser != "" {
		if u, err := user.Lookup(sudoUser); err == nil {
			return filepath.Join(u.HomeDir, ".config")
		}
	}
	// Use HOME env var directly — most reliable on Linux
	if home := os.Getenv("HOME"); home != "" {
		return filepath.Join(home, ".config")
	}
	// Current user's home dir
	if u, err := user.Current(); err == nil {
		return filepath.Join(u.HomeDir, ".config")
	}
	return os.TempDir()
}

func NewStore() (*Store, error) {
	dir := filepath.Join(realConfigDir(), "openvpn-gui")
	if err := os.MkdirAll(dir, 0700); err != nil {
		return nil, err
	}
	s := &Store{path: filepath.Join(dir, "data.json")}
	_ = s.Load()
	return s, nil
}

func (s *Store) Load() error {
	data, err := os.ReadFile(s.path)
	if err != nil {
		if os.IsNotExist(err) {
			return nil
		}
		return err
	}
	return json.Unmarshal(data, &s.Data)
}

func (s *Store) Save() error {
	data, err := json.MarshalIndent(s.Data, "", "  ")
	if err != nil {
		return err
	}
	return os.WriteFile(s.path, data, 0600)
}

func (s *Store) AddProfile(p Profile) {
	s.Data.Profiles = append(s.Data.Profiles, p)
}

func (s *Store) UpdateProfile(p Profile) {
	for i, existing := range s.Data.Profiles {
		if existing.ID == p.ID {
			s.Data.Profiles[i] = p
			return
		}
	}
}

func (s *Store) DeleteProfile(id string) {
	profiles := s.Data.Profiles[:0]
	for _, p := range s.Data.Profiles {
		if p.ID != id {
			profiles = append(profiles, p)
		}
	}
	s.Data.Profiles = profiles
}

func (s *Store) GetProfile(id string) (Profile, bool) {
	for _, p := range s.Data.Profiles {
		if p.ID == id {
			return p, true
		}
	}
	return Profile{}, false
}

func (s *Store) AddProxy(p ProxyConfig) {
	s.Data.Proxies = append(s.Data.Proxies, p)
}

func (s *Store) UpdateProxy(p ProxyConfig) {
	for i, existing := range s.Data.Proxies {
		if existing.ID == p.ID {
			s.Data.Proxies[i] = p
			return
		}
	}
}

func (s *Store) DeleteProxy(id string) {
	proxies := s.Data.Proxies[:0]
	for _, p := range s.Data.Proxies {
		if p.ID != id {
			proxies = append(proxies, p)
		}
	}
	s.Data.Proxies = proxies
}

func (s *Store) GetProxy(id string) (ProxyConfig, bool) {
	for _, p := range s.Data.Proxies {
		if p.ID == id {
			return p, true
		}
	}
	return ProxyConfig{}, false
}
