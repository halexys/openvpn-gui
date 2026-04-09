package screens

import (
	"fmt"

	"fyne.io/fyne/v2"
	"fyne.io/fyne/v2/container"
	"fyne.io/fyne/v2/dialog"
	"fyne.io/fyne/v2/widget"

	"openvpn-gui/internal/storage"
)

// ProxiesScreen manages proxy configurations.
type ProxiesScreen struct {
	store  *storage.Store
	window fyne.Window
	list   *widget.List
	// selected index
	selected int
}

// NewProxiesScreen creates the proxy management tab content.
func NewProxiesScreen(store *storage.Store, window fyne.Window) fyne.CanvasObject {
	s := &ProxiesScreen{store: store, window: window, selected: -1}
	return s.build()
}

func (s *ProxiesScreen) build() fyne.CanvasObject {
	s.list = widget.NewList(
		func() int { return len(s.store.Data.Proxies) },
		func() fyne.CanvasObject { return widget.NewLabel("") },
		func(id widget.ListItemID, item fyne.CanvasObject) {
			p := s.store.Data.Proxies[id]
			label := item.(*widget.Label)
			if p.Host != "" {
				label.SetText(fmt.Sprintf("%s  (%s:%s)", p.Name, p.Host, p.Port))
			} else {
				label.SetText(p.Name)
			}
		},
	)
	s.list.OnSelected = func(id widget.ListItemID) {
		s.selected = id
	}
	s.list.OnUnselected = func(_ widget.ListItemID) {
		s.selected = -1
	}

	addBtn := widget.NewButton("Add", func() { s.showDialog(nil) })
	editBtn := widget.NewButton("Edit", func() {
		if s.selected < 0 || s.selected >= len(s.store.Data.Proxies) {
			return
		}
		p := s.store.Data.Proxies[s.selected]
		s.showDialog(&p)
	})
	deleteBtn := widget.NewButton("Delete", func() {
		if s.selected < 0 || s.selected >= len(s.store.Data.Proxies) {
			return
		}
		p := s.store.Data.Proxies[s.selected]
		dialog.ShowConfirm("Delete Proxy", "Delete proxy \""+p.Name+"\"?", func(ok bool) {
			if !ok {
				return
			}
			s.store.DeleteProxy(p.ID)
			_ = s.store.Save()
			s.selected = -1
			s.list.Refresh()
		}, s.window)
	})

	buttons := container.NewHBox(addBtn, editBtn, deleteBtn)
	return container.NewBorder(nil, buttons, nil, nil, s.list)
}

func (s *ProxiesScreen) showDialog(existing *storage.ProxyConfig) {
	nameEntry := widget.NewEntry()
	hostEntry := widget.NewEntry()
	portEntry := widget.NewEntry()
	authTypes := []string{"none", "basic", "ntlm"}
	authSelect := widget.NewSelect(authTypes, nil)
	authSelect.SetSelected("none")
	userEntry := widget.NewEntry()
	passEntry := widget.NewPasswordEntry()

	if existing != nil {
		nameEntry.SetText(existing.Name)
		hostEntry.SetText(existing.Host)
		portEntry.SetText(existing.Port)
		at := existing.AuthType
		if at == "" {
			at = "none"
		}
		authSelect.SetSelected(at)
		userEntry.SetText(existing.Username)
		passEntry.SetText(existing.Password)
	}

	hostEntry.SetPlaceHolder("proxy.example.com")
	portEntry.SetPlaceHolder("8080")
	userEntry.SetPlaceHolder("username (optional)")

	form := widget.NewForm(
		widget.NewFormItem("Name", nameEntry),
		widget.NewFormItem("Host", hostEntry),
		widget.NewFormItem("Port", portEntry),
		widget.NewFormItem("Auth Type", authSelect),
		widget.NewFormItem("Username", userEntry),
		widget.NewFormItem("Password", passEntry),
	)

	title := "Add Proxy"
	if existing != nil {
		title = "Edit Proxy"
	}

	dlg := dialog.NewCustomConfirm(title, "Save", "Cancel", form, func(ok bool) {
		if !ok {
			return
		}
		authType := authSelect.Selected
		if authType == "none" {
			authType = ""
		}
		if existing != nil {
			existing.Name = nameEntry.Text
			existing.Host = hostEntry.Text
			existing.Port = portEntry.Text
			existing.AuthType = authType
			existing.Username = userEntry.Text
			existing.Password = passEntry.Text
			s.store.UpdateProxy(*existing)
		} else {
			p := storage.ProxyConfig{
				ID:       generateID(),
				Name:     nameEntry.Text,
				Host:     hostEntry.Text,
				Port:     portEntry.Text,
				AuthType: authType,
				Username: userEntry.Text,
				Password: passEntry.Text,
			}
			s.store.AddProxy(p)
		}
		_ = s.store.Save()
		s.list.Refresh()
	}, s.window)
	dlg.Resize(fyne.NewSize(400, 320))
	dlg.Show()
}
