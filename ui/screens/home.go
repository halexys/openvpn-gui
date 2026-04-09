package screens

import (
	"fmt"
	"strings"
	"time"

	"fyne.io/fyne/v2"
	"fyne.io/fyne/v2/container"
	"fyne.io/fyne/v2/widget"

	"openvpn-gui/internal/storage"
	"openvpn-gui/internal/vpn"
)

// HomeScreen is the main connection screen.
type HomeScreen struct {
	store   *storage.Store
	manager *vpn.Manager
	window  fyne.Window

	profileSelect *widget.Select
	proxySelect   *widget.Select
	connectBtn    *widget.Button
	statusLabel   *widget.Label
	timerLabel    *widget.Label
	rxRateLabel   *widget.Label
	txRateLabel   *widget.Label
	rxTotalLabel  *widget.Label
	txTotalLabel  *widget.Label
	logEntry      *widget.Entry

	connectedAt time.Time
	timerTicker *time.Ticker
	timerStop   chan struct{}
	lastRx      int64
	lastTx      int64
	totalRx     int64
	totalTx     int64
	isConnected bool
}

// HomeScreenController exposes Refresh so app.go can call it when switching tabs.
type HomeScreenController struct {
	Content fyne.CanvasObject
	h       *HomeScreen
}

func (c *HomeScreenController) Refresh() {
	c.h.refreshSelects()
}

// NewHomeScreen creates the home/connection screen.
func NewHomeScreen(s *storage.Store, mgr *vpn.Manager, window fyne.Window) *HomeScreenController {
	h := &HomeScreen{store: s, manager: mgr, window: window}
	return &HomeScreenController{Content: h.build(), h: h}
}

func (h *HomeScreen) build() fyne.CanvasObject {
	h.profileSelect = widget.NewSelect(h.profileNames(), func(name string) {
		for _, p := range h.store.Data.Profiles {
			if p.Name == name {
				h.store.Data.LastProfileID = p.ID
				_ = h.store.Save()
				break
			}
		}
	})
	// Restore last selected profile
	restored := false
	for _, p := range h.store.Data.Profiles {
		if p.ID == h.store.Data.LastProfileID {
			h.profileSelect.SetSelected(p.Name)
			restored = true
			break
		}
	}
	if !restored && len(h.store.Data.Profiles) > 0 {
		h.profileSelect.SetSelectedIndex(0)
	}

	h.proxySelect = widget.NewSelect(h.proxyNames(), func(name string) {
		for _, p := range h.store.Data.Proxies {
			if p.Name == name {
				h.store.Data.LastProxyID = p.ID
				_ = h.store.Save()
				return
			}
		}
		// "None" selected
		h.store.Data.LastProxyID = ""
		_ = h.store.Save()
	})
	// Restore last selected proxy
	proxyRestored := false
	for _, p := range h.store.Data.Proxies {
		if p.ID == h.store.Data.LastProxyID {
			h.proxySelect.SetSelected(p.Name)
			proxyRestored = true
			break
		}
	}
	if !proxyRestored {
		h.proxySelect.SetSelected("None")
	}

	h.connectBtn = widget.NewButton("Connect", h.onConnectToggle)
	h.connectBtn.Importance = widget.HighImportance

	h.statusLabel = widget.NewLabel("Disconnected")
	h.timerLabel = widget.NewLabel("00:00:00")

	h.rxRateLabel = widget.NewLabel("RX: 0 B/s")
	h.txRateLabel = widget.NewLabel("TX: 0 B/s")
	h.rxTotalLabel = widget.NewLabel("RX: Total: 0 B")
	h.txTotalLabel = widget.NewLabel("TX: Total: 0 B")

	statsRow := container.NewHBox(
		h.rxRateLabel, h.txRateLabel, h.rxTotalLabel, h.txTotalLabel,
	)

	h.logEntry = widget.NewMultiLineEntry()
	h.logEntry.SetPlaceHolder("VPN log output will appear here...")
	h.logEntry.Wrapping = fyne.TextWrapWord
	logScroll := container.NewScroll(h.logEntry)
	logScroll.SetMinSize(fyne.NewSize(0, 200))

	topForm := widget.NewForm(
		widget.NewFormItem("Profile", h.profileSelect),
		widget.NewFormItem("Proxy", h.proxySelect),
	)

	statusBar := container.NewHBox(
		widget.NewLabel("Status:"), h.statusLabel,
		widget.NewLabel("  Time:"), h.timerLabel,
	)

	go h.listenEvents()

	return container.NewVBox(
		topForm,
		h.connectBtn,
		statusBar,
		statsRow,
		widget.NewSeparator(),
		widget.NewLabel("Log:"),
		logScroll,
	)
}

// refreshSelects updates the profile and proxy dropdowns from the current store data.
func (h *HomeScreen) refreshSelects() {
	h.profileSelect.Options = h.profileNames()
	h.profileSelect.Refresh()
	// Restore by saved ID, fall back to current selection, then first item
	restored := false
	for _, p := range h.store.Data.Profiles {
		if p.ID == h.store.Data.LastProfileID {
			h.profileSelect.SetSelected(p.Name)
			restored = true
			break
		}
	}
	if !restored {
		if h.profileSelect.Selected != "" {
			h.profileSelect.SetSelected(h.profileSelect.Selected)
		} else if len(h.store.Data.Profiles) > 0 {
			h.profileSelect.SetSelectedIndex(0)
		}
	}

	h.proxySelect.Options = h.proxyNames()
	h.proxySelect.Refresh()
	proxyRestored := false
	for _, p := range h.store.Data.Proxies {
		if p.ID == h.store.Data.LastProxyID {
			h.proxySelect.SetSelected(p.Name)
			proxyRestored = true
			break
		}
	}
	if !proxyRestored {
		h.proxySelect.SetSelected("None")
	}
}

func (h *HomeScreen) profileNames() []string {
	names := make([]string, len(h.store.Data.Profiles))
	for i, p := range h.store.Data.Profiles {
		names[i] = p.Name
	}
	return names
}

func (h *HomeScreen) proxyNames() []string {
	names := []string{"None"}
	for _, p := range h.store.Data.Proxies {
		names = append(names, p.Name)
	}
	return names
}

func (h *HomeScreen) selectedProfile() (storage.Profile, bool) {
	idx := h.profileSelect.SelectedIndex()
	if idx < 0 || idx >= len(h.store.Data.Profiles) {
		return storage.Profile{}, false
	}
	return h.store.Data.Profiles[idx], true
}

func (h *HomeScreen) selectedProxy() *storage.ProxyConfig {
	if h.proxySelect.Selected == "None" || h.proxySelect.Selected == "" {
		return nil
	}
	for _, p := range h.store.Data.Proxies {
		if p.Name == h.proxySelect.Selected {
			cp := p
			return &cp
		}
	}
	return nil
}

func (h *HomeScreen) onConnectToggle() {
	// While connecting the button shows "Cancel" — same action as disconnect
	if h.isConnected || h.connectBtn.Text == "Cancel" {
		h.manager.Disconnect()
		h.setDisconnected()
		return
	}

	profile, ok := h.selectedProfile()
	if !ok {
		h.appendLog("No profile selected.")
		return
	}

	proxy := h.selectedProxy()
	h.statusLabel.SetText("Connecting...")
	h.connectBtn.Disable()

	// Show Cancel button while connecting
	h.connectBtn.SetText("Cancel")
	h.connectBtn.Importance = widget.DangerImportance
	h.connectBtn.Enable()

	go func() {
		err := h.manager.Connect(profile, proxy)
		if err != nil {
			h.appendLog("Error: " + err.Error())
			h.statusLabel.SetText("Failed: " + err.Error())
			h.connectBtn.SetText("Connect")
			h.connectBtn.Importance = widget.HighImportance
			h.connectBtn.Enable()
		}
	}()
}

func (h *HomeScreen) listenEvents() {
	for ev := range h.manager.Subscribe() {
		switch ev.Type {
		case vpn.EventState:
			h.handleState(ev)
		case vpn.EventByteCount:
			h.handleByteCount(ev)
		case vpn.EventLog:
			h.appendLog(ev.LogMessage)
		}
	}
}

func (h *HomeScreen) handleState(ev vpn.VPNEvent) {
	switch ev.State {
	case "CONNECTED":
		h.isConnected = true
		h.connectedAt = time.Now()
		h.connectBtn.SetText("Disconnect")
		h.connectBtn.Importance = widget.DangerImportance
		h.connectBtn.Enable()
		label := "Connected"
		if ev.RemoteIP != "" {
			label = "Connected to " + ev.RemoteIP
		}
		h.statusLabel.SetText(label)
		h.startTimer()
	case "RECONNECTING":
		h.statusLabel.SetText("Reconnecting...")
	case "EXITING":
		h.setDisconnected()
	}
	h.appendLog("State: " + ev.State + " " + ev.Description)
}

func (h *HomeScreen) handleByteCount(ev vpn.VPNEvent) {
	rxDelta := ev.RxBytes - h.lastRx
	txDelta := ev.TxBytes - h.lastTx
	h.lastRx = ev.RxBytes
	h.lastTx = ev.TxBytes
	if rxDelta < 0 {
		rxDelta = 0
	}
	if txDelta < 0 {
		txDelta = 0
	}
	h.totalRx = ev.RxBytes
	h.totalTx = ev.TxBytes

	h.rxRateLabel.SetText("RX: " + formatSpeed(rxDelta))
	h.txRateLabel.SetText("TX: " + formatSpeed(txDelta))
	h.rxTotalLabel.SetText("RX: Total: " + formatBytes(h.totalRx))
	h.txTotalLabel.SetText("TX: Total: " + formatBytes(h.totalTx))
}

func (h *HomeScreen) setDisconnected() {
	h.isConnected = false
	h.stopTimer()
	h.connectBtn.SetText("Connect")
	h.connectBtn.Importance = widget.HighImportance
	h.connectBtn.Enable()
	h.statusLabel.SetText("Disconnected")
	h.timerLabel.SetText("00:00:00")
	h.rxRateLabel.SetText("RX: 0 B/s")
	h.txRateLabel.SetText("TX: 0 B/s")
	h.rxTotalLabel.SetText("RX: Total: 0 B")
	h.txTotalLabel.SetText("TX: Total: 0 B")
	h.lastRx = 0
	h.lastTx = 0
	h.totalRx = 0
	h.totalTx = 0
}

func (h *HomeScreen) startTimer() {
	h.stopTimer()
	h.timerStop = make(chan struct{})
	h.timerTicker = time.NewTicker(time.Second)
	go func() {
		for {
			select {
			case <-h.timerStop:
				return
			case <-h.timerTicker.C:
				dur := time.Since(h.connectedAt)
				h.timerLabel.SetText(formatDuration(dur))
			}
		}
	}()
}

func (h *HomeScreen) stopTimer() {
	if h.timerTicker != nil {
		h.timerTicker.Stop()
	}
	if h.timerStop != nil {
		select {
		case <-h.timerStop:
		default:
			close(h.timerStop)
		}
	}
}

func (h *HomeScreen) appendLog(msg string) {
	current := h.logEntry.Text
	if current != "" && !strings.HasSuffix(current, "\n") {
		current += "\n"
	}
	h.logEntry.SetText(current + msg)
	h.logEntry.CursorRow = strings.Count(h.logEntry.Text, "\n")
}

func formatDuration(d time.Duration) string {
	d = d.Round(time.Second)
	hh := int(d.Hours())
	mm := int(d.Minutes()) % 60
	ss := int(d.Seconds()) % 60
	return fmt.Sprintf("%02d:%02d:%02d", hh, mm, ss)
}

func formatBytes(b int64) string {
	const (
		KB = 1024
		MB = KB * 1024
		GB = MB * 1024
	)
	switch {
	case b >= GB:
		return fmt.Sprintf("%.2f GB", float64(b)/float64(GB))
	case b >= MB:
		return fmt.Sprintf("%.2f MB", float64(b)/float64(MB))
	case b >= KB:
		return fmt.Sprintf("%.2f KB", float64(b)/float64(KB))
	default:
		return fmt.Sprintf("%d B", b)
	}
}

func formatSpeed(bps int64) string {
	return formatBytes(bps) + "/s"
}
