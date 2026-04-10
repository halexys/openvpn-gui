package ui

import (
	"fyne.io/fyne/v2"
	"fyne.io/fyne/v2/app"
	"fyne.io/fyne/v2/container"
	"fyne.io/fyne/v2/dialog"

	"openvpn-gui/internal/storage"
	"openvpn-gui/internal/vpn"
	"openvpn-gui/ui/screens"
)

// Run initialises the application and starts the event loop.
func Run() {
	a := app.NewWithID("com.openvpn-gui")
	a.Settings().SetTheme(&darkTheme{})
	w := a.NewWindow("OpenVPN GUI — Desconectado")
	w.Resize(fyne.NewSize(700, 540))

	store, err := storage.NewStore()
	if err != nil {
		store = &storage.Store{}
	}

	manager := vpn.NewManager()

	homeCtrl := screens.NewHomeScreen(store, manager, w)
	profilesContent := screens.NewProfilesScreen(store, w)
	proxiesContent := screens.NewProxiesScreen(store, w)

	tabs := container.NewAppTabs(
		container.NewTabItem("Home", homeCtrl.Content),
		container.NewTabItem("Profiles", profilesContent),
		container.NewTabItem("Proxies", proxiesContent),
	)

	tabs.OnChanged = func(tab *container.TabItem) {
		if tab.Text == "Home" {
			homeCtrl.Refresh()
		}
	}

	w.SetContent(tabs)

	// Update window title with connection state
	go func() {
		for ev := range manager.Subscribe() {
			if ev.Type == vpn.EventState {
				switch ev.State {
				case "CONNECTED":
					title := "OpenVPN GUI — Conectado"
					if ev.RemoteIP != "" {
						title += " (" + ev.RemoteIP + ")"
					}
					w.SetTitle(title)
				case "CONNECTING", "WAIT", "AUTH", "GET_CONFIG", "ASSIGN_IP", "ADD_ROUTES", "RESOLVE", "TCP_CONNECT":
					w.SetTitle("OpenVPN GUI — Conectando...")
				default:
					w.SetTitle("OpenVPN GUI — Desconectado")
				}
			}
		}
	}()

	hasTray := setupTray(a, w, manager)

	// Close button: minimize to tray if available, otherwise confirm quit
	w.SetCloseIntercept(func() {
		if hasTray {
			w.Hide()
		} else {
			dialog.ShowConfirm("Salir", "¿Salir de OpenVPN GUI?\n(La VPN se desconectará si está activa)",
				func(ok bool) {
					if ok {
						manager.Disconnect()
						a.Quit()
					}
				}, w)
		}
	})

	w.ShowAndRun()
}
