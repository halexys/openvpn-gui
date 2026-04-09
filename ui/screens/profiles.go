package screens

import (
	"fmt"
	"path/filepath"
	"time"

	"fyne.io/fyne/v2"
	"fyne.io/fyne/v2/container"
	"fyne.io/fyne/v2/dialog"
	"fyne.io/fyne/v2/storage"
	"fyne.io/fyne/v2/widget"

	store "openvpn-gui/internal/storage"
	"openvpn-gui/internal/config"
	"openvpn-gui/internal/vpn"
)

// generateID creates a simple time-based ID string.
func generateID() string {
	return fmt.Sprintf("%d", time.Now().UnixNano())
}

// ProfilesScreen manages VPN profiles.
type ProfilesScreen struct {
	store    *store.Store
	window   fyne.Window
	list     *widget.List
	selected int
}

// NewProfilesScreen creates the profile management tab content.
func NewProfilesScreen(s *store.Store, window fyne.Window) fyne.CanvasObject {
	ps := &ProfilesScreen{store: s, window: window, selected: -1}
	return ps.build()
}

func (s *ProfilesScreen) build() fyne.CanvasObject {
	s.list = widget.NewList(
		func() int { return len(s.store.Data.Profiles) },
		func() fyne.CanvasObject {
			nameLabel := widget.NewLabel("")
			nameLabel.TextStyle = fyne.TextStyle{Bold: true}
			editBtn := widget.NewButton("Edit", nil)
			editBtn.Importance = widget.LowImportance
			return container.NewBorder(nil, nil, nil, editBtn, nameLabel)
		},
		func(id widget.ListItemID, item fyne.CanvasObject) {
			if id >= len(s.store.Data.Profiles) {
				return
			}
			p := s.store.Data.Profiles[id]
			box := item.(*fyne.Container)
			box.Objects[0].(*widget.Label).SetText(p.Name)
			box.Objects[1].(*widget.Button).OnTapped = func() {
				prof := s.store.Data.Profiles[id]
				s.showDialog(&prof)
			}
		},
	)
	s.list.OnSelected = func(id widget.ListItemID) { s.selected = id }
	s.list.OnUnselected = func(_ widget.ListItemID) { s.selected = -1 }

	addBtn := widget.NewButton("Add", func() { s.showDialog(nil) })
	setupSudoBtn := widget.NewButton("⚙ Setup privilegios (una vez)", func() {
		if err := vpn.InstallPolkitPolicy(); err != nil {
			dialog.ShowError(err, s.window)
		} else {
			dialog.ShowInformation("Listo", "Polkit policy instalada.\nOpenVPN correrá sin pedir contraseña.", s.window)
		}
	})
	editBtn := widget.NewButton("Edit", func() {
		if s.selected < 0 || s.selected >= len(s.store.Data.Profiles) {
			dialog.ShowInformation("No selection", "Tap a profile in the list to edit it.", s.window)
			return
		}
		p := s.store.Data.Profiles[s.selected]
		s.showDialog(&p)
	})
	deleteBtn := widget.NewButton("Delete", func() {
		if s.selected < 0 || s.selected >= len(s.store.Data.Profiles) {
			dialog.ShowInformation("No selection", "Tap a profile in the list first.", s.window)
			return
		}
		p := s.store.Data.Profiles[s.selected]
		dialog.ShowConfirm("Delete Profile", "Delete profile \""+p.Name+"\"?", func(ok bool) {
			if !ok {
				return
			}
			s.store.DeleteProfile(p.ID)
			_ = s.store.Save()
			s.selected = -1
			s.list.Refresh()
		}, s.window)
	})

	buttons := container.NewHBox(addBtn, editBtn, deleteBtn, setupSudoBtn)
	return container.NewBorder(nil, buttons, nil, nil, s.list)
}


func (s *ProfilesScreen) proxyOptions() ([]string, []string) {
	names := []string{"None"}
	ids := []string{""}
	for _, px := range s.store.Data.Proxies {
		names = append(names, px.Name)
		ids = append(ids, px.ID)
	}
	return names, ids
}

func (s *ProfilesScreen) showDialog(existing *store.Profile) {
	nameEntry := widget.NewEntry()
	userEntry := widget.NewEntry()
	passEntry := widget.NewPasswordEntry()
	ovpnContent := ""
	ovpnLabel := widget.NewLabel("No file selected")

	proxyNames, proxyIDs := s.proxyOptions()
	proxySelect := widget.NewSelect(proxyNames, nil)
	proxySelect.SetSelected("None")

	importFoundLabel := widget.NewLabel("")

	if existing != nil {
		nameEntry.SetText(existing.Name)
		userEntry.SetText(existing.Username)
		passEntry.SetText(existing.Password)
		ovpnContent = existing.OvpnContent
		ovpnLabel.SetText("(existing config loaded)")
		// Select proxy
		for i, id := range proxyIDs {
			if id == existing.ProxyID {
				proxySelect.SetSelected(proxyNames[i])
				break
			}
		}
	}

	importBtn := widget.NewButton("Import .ovpn file...", func() {
		fd := dialog.NewFileOpen(func(rc fyne.URIReadCloser, err error) {
			if err != nil || rc == nil {
				return
			}
			defer rc.Close()
			data := make([]byte, 0, 65536)
			buf := make([]byte, 4096)
			for {
				n, rerr := rc.Read(buf)
				data = append(data, buf[:n]...)
				if rerr != nil {
					break
				}
			}
			// Resolve baseDir so relative paths like pass.txt work
			baseDir := ""
			if p := rc.URI().Path(); p != "" {
				baseDir = filepath.Dir(p)
			}
			parsed := config.ParseOvpn(string(data), baseDir)
			ovpnContent = parsed.StrippedContent
			ovpnLabel.SetText("Loaded: " + rc.URI().Name())

			info := ""
			if parsed.Username != "" {
				userEntry.SetText(parsed.Username)
				passEntry.SetText(parsed.Password)
				info += "Credentials found. "
			}
			if parsed.ProxyHost != "" {
				info += fmt.Sprintf("Proxy found: %s:%s (%s). ", parsed.ProxyHost, parsed.ProxyPort, parsed.ProxyAuthType)
			}
			if info != "" {
				importFoundLabel.SetText(info)
			}
		}, s.window)
		fd.SetFilter(storage.NewExtensionFileFilter([]string{".ovpn", ".conf"}))
		fd.Show()
	})

	form := container.NewVBox(
		widget.NewForm(
			widget.NewFormItem("Name", nameEntry),
		),
		importBtn,
		ovpnLabel,
		importFoundLabel,
		widget.NewForm(
			widget.NewFormItem("Username", userEntry),
			widget.NewFormItem("Password", passEntry),
			widget.NewFormItem("Default Proxy", proxySelect),
		),
	)

	title := "Add Profile"
	if existing != nil {
		title = "Edit Profile"
	}

	dlg := dialog.NewCustomConfirm(title, "Save", "Cancel", form, func(ok bool) {
		if !ok {
			return
		}
		// Resolve proxy ID
		selectedProxyID := ""
		for i, name := range proxyNames {
			if name == proxySelect.Selected {
				selectedProxyID = proxyIDs[i]
				break
			}
		}

		if existing != nil {
			existing.Name = nameEntry.Text
			existing.OvpnContent = ovpnContent
			existing.Username = userEntry.Text
			existing.Password = passEntry.Text
			existing.ProxyID = selectedProxyID
			s.store.UpdateProfile(*existing)
		} else {
			p := store.Profile{
				ID:          generateID(),
				Name:        nameEntry.Text,
				OvpnContent: ovpnContent,
				Username:    userEntry.Text,
				Password:    passEntry.Text,
				ProxyID:     selectedProxyID,
			}
			s.store.AddProfile(p)
		}
		_ = s.store.Save()
		s.list.Refresh()
	}, s.window)
	dlg.Resize(fyne.NewSize(480, 400))
	dlg.Show()
}
