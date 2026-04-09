package ui

import (
	"bytes"
	"image"
	"image/color"
	"image/draw"
	"image/png"
	"math"

	"fyne.io/fyne/v2"
	"fyne.io/fyne/v2/driver/desktop"

	"openvpn-gui/internal/vpn"
)

// setupTray configures the system tray if the desktop driver supports it.
// Returns true if tray is available.
func setupTray(a fyne.App, w fyne.Window, manager *vpn.Manager) bool {
	desk, ok := a.(desktop.App)
	if !ok {
		return false
	}

	openItem := fyne.NewMenuItem("Abrir", func() {
		w.Show()
		w.RequestFocus()
	})

	statusItem := fyne.NewMenuItem("Desconectado", nil)
	statusItem.Disabled = true

	quitItem := fyne.NewMenuItem("Salir", func() {
		manager.Disconnect()
		a.Quit()
	})

	menu := fyne.NewMenu("OpenVPN GUI", openItem, fyne.NewMenuItemSeparator(), statusItem, fyne.NewMenuItemSeparator(), quitItem)
	desk.SetSystemTrayMenu(menu)
	desk.SetSystemTrayIcon(makeTrayIcon(false))

	go func() {
		for ev := range manager.Subscribe() {
			if ev.Type == vpn.EventState {
				switch ev.State {
				case "CONNECTED":
					desk.SetSystemTrayIcon(makeTrayIcon(true))
					label := "Conectado"
					if ev.RemoteIP != "" {
						label = "Conectado — " + ev.RemoteIP
					}
					statusItem.Label = label
					menu.Refresh()
				case "CONNECTING", "WAIT", "AUTH", "GET_CONFIG", "ASSIGN_IP", "ADD_ROUTES", "RESOLVE", "TCP_CONNECT":
					desk.SetSystemTrayIcon(makeTrayIcon(false))
					statusItem.Label = "Conectando..."
					menu.Refresh()
				case "EXITING", "RECONNECTING":
					desk.SetSystemTrayIcon(makeTrayIcon(false))
					statusItem.Label = "Desconectado"
					menu.Refresh()
				}
			}
		}
	}()

	return true
}

// makeTrayIcon draws a shield-style 22x22 icon.
// Green shield = connected, grey shield with red dot = disconnected.
func makeTrayIcon(connected bool) fyne.Resource {
	const size = 22
	img := image.NewRGBA(image.Rect(0, 0, size, size))

	// Transparent background
	draw.Draw(img, img.Bounds(), image.Transparent, image.Point{}, draw.Src)

	cx := float64(size) / 2
	// Shield color
	var shieldColor color.RGBA
	if connected {
		shieldColor = color.RGBA{R: 40, G: 180, B: 60, A: 255}
	} else {
		shieldColor = color.RGBA{R: 100, G: 100, B: 110, A: 255}
	}

	// Draw shield shape pixel by pixel
	for y := 0; y < size; y++ {
		for x := 0; x < size; x++ {
			fx := float64(x)
			fy := float64(y)

			// Shield outline: top half is rounded rectangle, bottom narrows to point
			normalY := fy / float64(size)
			halfW := cx * (1.0 - math.Max(0, normalY-0.5)*1.6)
			left := cx - halfW + 1
			right := cx + halfW - 1

			if normalY < 0.15 {
				// Rounded top
				radius := 3.0
				if fx >= left+radius && fx <= right-radius {
					if fy >= 1 {
						img.SetRGBA(x, y, shieldColor)
					}
				} else {
					// Corner rounding
					var cornerX, cornerY float64
					if fx < cx {
						cornerX, cornerY = left+radius, 1+radius
					} else {
						cornerX, cornerY = right-radius, 1+radius
					}
					dist := math.Sqrt((fx-cornerX)*(fx-cornerX) + (fy-cornerY)*(fy-cornerY))
					if dist <= radius {
						img.SetRGBA(x, y, shieldColor)
					}
				}
			} else if normalY < 0.85 {
				if fx >= left && fx <= right {
					img.SetRGBA(x, y, shieldColor)
				}
			} else {
				// Pointed bottom
				if fx >= left && fx <= right {
					img.SetRGBA(x, y, shieldColor)
				}
			}
		}
	}

	// Draw white checkmark if connected, red dot if not
	if connected {
		// Checkmark: / shape then \ reversed
		pts := [][2]int{{7, 12}, {9, 14}, {10, 14}, {15, 8}, {15, 9}, {10, 15}, {9, 15}, {7, 13}}
		for _, p := range pts {
			if p[0] >= 0 && p[0] < size && p[1] >= 0 && p[1] < size {
				img.SetRGBA(p[0], p[1], color.RGBA{255, 255, 255, 255})
			}
		}
		// Thicken checkmark
		for _, p := range [][2]int{{8, 13}, {9, 14}, {10, 14}, {11, 13}, {12, 11}, {13, 10}, {14, 9}} {
			img.SetRGBA(p[0], p[1], color.RGBA{255, 255, 255, 255})
		}
	} else {
		// Red dot in center of shield
		dotC := color.RGBA{R: 220, G: 40, B: 40, A: 255}
		dotCx, dotCy := cx, float64(size)*0.48
		for y := 0; y < size; y++ {
			for x := 0; x < size; x++ {
				d := math.Sqrt(math.Pow(float64(x)-dotCx, 2) + math.Pow(float64(y)-dotCy, 2))
				if d <= 3.5 {
					img.SetRGBA(x, y, dotC)
				}
			}
		}
	}

	var buf bytes.Buffer
	_ = png.Encode(&buf, img)
	name := "disconnected.png"
	if connected {
		name = "connected.png"
	}
	return fyne.NewStaticResource(name, buf.Bytes())
}
