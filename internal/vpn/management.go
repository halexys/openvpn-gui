package vpn

import (
	"bufio"
	"fmt"
	"net"
	"strings"
	"time"
)

// EventType classifies VPN management events.
type EventType int

const (
	EventState    EventType = iota // VPN state change
	EventByteCount                 // Traffic stats
	EventLog                       // Log line
)

// VPNEvent carries a single event from the management interface.
type VPNEvent struct {
	Type        EventType
	State       string // e.g. CONNECTED, RECONNECTING, EXITING
	Description string
	LocalIP     string
	RemoteIP    string
	RxBytes     int64
	TxBytes     int64
	LogMessage  string
}

// ManagementClient connects to the OpenVPN management interface.
type ManagementClient struct {
	addr   string
	conn   net.Conn
	Events chan VPNEvent
	done   chan struct{}
}

// NewManagementClient creates a client but does not connect yet.
func NewManagementClient(port int) *ManagementClient {
	return &ManagementClient{
		addr:   fmt.Sprintf("127.0.0.1:%d", port),
		Events: make(chan VPNEvent, 64),
		done:   make(chan struct{}),
	}
}

// Connect dials the management socket with retries, then starts reading.
func (m *ManagementClient) Connect() error {
	var conn net.Conn
	var err error
	for i := 0; i < 20; i++ {
		conn, err = net.DialTimeout("tcp", m.addr, 2*time.Second)
		if err == nil {
			break
		}
		time.Sleep(500 * time.Millisecond)
	}
	if err != nil {
		return fmt.Errorf("management connect: %w", err)
	}
	m.conn = conn
	go m.readLoop()
	// Subscribe to real-time events
	m.send("bytecount 1\n")
	m.send("state on\n")
	m.send("log on\n")
	// Query current state in case VPN already connected before we subscribed
	m.send("state\n")
	return nil
}

func (m *ManagementClient) send(cmd string) {
	if m.conn != nil {
		_, _ = m.conn.Write([]byte(cmd))
	}
}

// Disconnect sends SIGTERM and closes the connection.
func (m *ManagementClient) Disconnect() {
	m.send("signal SIGTERM\n")
	time.Sleep(300 * time.Millisecond)
	m.Close()
}

// Close shuts down the management connection.
func (m *ManagementClient) Close() {
	select {
	case <-m.done:
	default:
		close(m.done)
	}
	if m.conn != nil {
		_ = m.conn.Close()
	}
}

func (m *ManagementClient) readLoop() {
	defer func() {
		select {
		case <-m.done:
		default:
			close(m.done)
		}
	}()

	scanner := bufio.NewScanner(m.conn)
	for scanner.Scan() {
		select {
		case <-m.done:
			return
		default:
		}
		m.parseLine(scanner.Text())
	}
}

func (m *ManagementClient) parseStateFields(fields string) {
	parts := strings.SplitN(fields, ",", 5)
	ev := VPNEvent{Type: EventState}
	if len(parts) >= 2 {
		ev.State = parts[1]
	}
	if len(parts) >= 3 {
		ev.Description = parts[2]
	}
	if len(parts) >= 4 {
		ev.LocalIP = parts[3]
	}
	if len(parts) >= 5 {
		ev.RemoteIP = parts[4]
	}
	select {
	case m.Events <- ev:
	default:
	}
}

func (m *ManagementClient) parseLine(line string) {
	switch {
	case strings.HasPrefix(line, ">BYTECOUNT:"):
		// >BYTECOUNT:rx_bytes,tx_bytes
		rest := strings.TrimPrefix(line, ">BYTECOUNT:")
		parts := strings.SplitN(rest, ",", 2)
		if len(parts) == 2 {
			var rx, tx int64
			fmt.Sscanf(parts[0], "%d", &rx)
			fmt.Sscanf(parts[1], "%d", &tx)
			select {
			case m.Events <- VPNEvent{Type: EventByteCount, RxBytes: rx, TxBytes: tx}:
			default:
			}
		}

	case strings.HasPrefix(line, ">STATE:"):
		m.parseStateFields(strings.TrimPrefix(line, ">STATE:"))

	case line == "END", line == "SUCCESS: bytecount interval changed",
		strings.HasPrefix(line, "SUCCESS:"), strings.HasPrefix(line, "ERROR:"):
		// control responses — ignore

	default:
		// One-time state response from "state" command: "timestamp,STATE,desc,localip,remoteip"
		parts := strings.SplitN(line, ",", 5)
		if len(parts) >= 2 {
			known := map[string]bool{
				"CONNECTING": true, "WAIT": true, "AUTH": true,
				"GET_CONFIG": true, "ASSIGN_IP": true, "ADD_ROUTES": true,
				"CONNECTED": true, "RECONNECTING": true, "EXITING": true,
				"RESOLVE": true, "TCP_CONNECT": true,
			}
			if known[parts[1]] {
				m.parseStateFields(line)
			}
		}

	case strings.HasPrefix(line, ">LOG:"):
		// >LOG:timestamp,level,message
		rest := strings.TrimPrefix(line, ">LOG:")
		parts := strings.SplitN(rest, ",", 3)
		msg := ""
		if len(parts) >= 3 {
			msg = parts[2]
		} else if len(parts) >= 1 {
			msg = rest
		}
		select {
		case m.Events <- VPNEvent{Type: EventLog, LogMessage: msg}:
		default:
		}

	case strings.HasPrefix(line, ">PASSWORD:"):
		// Handle password requests (send empty to avoid hanging)
		m.send("password 'Auth' ''\n")
	}
}
