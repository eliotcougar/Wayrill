package tun

import (
	"bufio"
	"encoding/binary"
	"errors"
	"fmt"
	"io"
	"net"
	"net/netip"
	"os"
	"strconv"
	"sync"
	"time"

	"github.com/xtls/xray-core/transport/internet"
	"golang.org/x/sys/windows"
	"golang.zx2c4.com/wintun"
	"golang.zx2c4.com/wireguard/windows/tunnel/winipcfg"
)

// One private pipe in each direction per adapter session. Handles come only
// from the service's process creation allowlist, never from a graph.
type packetDevice struct {
	name    string
	rx, tx  *os.File
	reader  *bufio.Reader
	frames  []byte
	config  *Config
	stopDNS func()
	mu      sync.Mutex
	frame   [2 + 65535]byte

	// Frame a burst independently so single packets can reach the pipe
	// without waiting for every busy download. The Windows os.File write
	// lock serializes each complete write, including partial write retries.
	burstMu sync.Mutex
	burst   []byte
}

func sharedInbound(tag string) bool {
	return tag != "" && tag == os.Getenv("WAYRILL_ICS_TAG")
}

// The dialer controller belongs to the process. Each stack still needs
// its own uplink for source-bound ICMP, even with two adapters.
func wayrillOwnsDialer(tag string) bool {
	return !sharedInbound(tag) || os.Getenv("WAYRILL_PACKET_RX") == ""
}

func openPacketDevice(name, prefix string) (*packetDevice, error) {
	pipe := func(key string) (windows.Handle, error) {
		// Windows uses 32-bit handle values even in a 64-bit process.
		// Reject excess bits before passing the handle to the kernel.
		n, err := strconv.ParseUint(os.Getenv(key), 10, 32)
		if err != nil || n == 0 {
			return 0, fmt.Errorf("invalid %s", key)
		}
		h := windows.Handle(n)
		if t, err := windows.GetFileType(h); err != nil || t != windows.FILE_TYPE_PIPE {
			return 0, fmt.Errorf("invalid %s", key)
		}
		return h, nil
	}
	r, err := pipe(prefix + "_RX")
	if err != nil {
		return nil, err
	}
	w, err := pipe(prefix + "_TX")
	if err == nil && r == w {
		err = fmt.Errorf("%s requires distinct packet pipes", prefix)
	}
	if err != nil {
		windows.CloseHandle(r)
		return nil, err
	}
	rx := os.NewFile(uintptr(r), prefix+"_RX")
	tx := os.NewFile(uintptr(w), prefix+"_TX")
	return &packetDevice{name: name, rx: rx, tx: tx, reader: bufio.NewReaderSize(rx, 65536)}, nil
}

func wayrillDevice(config *Config, tag string) (Tun, error) {
	if os.Getenv("WAYRILL_PACKET_RX") == "" && os.Getenv("WAYRILL_ICS_RX") == "" {
		return NewTun(config)
	}
	shared := sharedInbound(tag)
	prefix := "WAYRILL_PACKET"
	if shared {
		prefix = "WAYRILL_ICS"
	}
	if config.AutoOutboundsInterface == "" || config.AutoOutboundsInterface == "auto" {
		return nil, fmt.Errorf("packet TUN requires a fixed uplink")
	}
	device, err := openPacketDevice(config.Name, prefix)
	if err != nil {
		return nil, err
	}
	if wayrillOwnsDialer(tag) {
		device.config = config
	}
	return device, nil
}

func (d *packetDevice) Name() (string, error) { return d.name, nil }

// Xray only uses this index to exclude TUN during automatic uplink discovery.
// Our fixed uplink is already selected before the service enables the adapter.
func (d *packetDevice) Index() (int, error) { return 0, nil }
func (d *packetDevice) Start() error {
	// DNS exclusions are process-local. They belong with the dialers, even
	// though Windows adapter configuration belongs to the other process.
	if d.config == nil || len(d.config.DNS) == 0 {
		return nil
	}
	servers := make([]netip.Addr, 0, len(d.config.DNS))
	for _, raw := range d.config.DNS {
		a, err := netip.ParseAddr(raw)
		if err != nil {
			return err
		}
		servers = append(servers, a)
	}
	var luid winipcfg.LUID
	refresh := func() {
		// During cold startup the service may still be acquiring the device.
		if luid == 0 {
			if iface, err := net.InterfaceByName(d.name); err == nil {
				luid, _ = winipcfg.LUIDFromIndex(uint32(iface.Index))
			}
		}
		if skipped, err := tunOnlyDNS(luid, servers); err == nil {
			internet.SkipDNSServers(skipped)
		}
	}
	internet.SkipDNSServers(servers)
	refresh()
	var resolver *savedResolver
	if BlocksSystemDNS(d.config.AutoSystemWfpBlockLeak) {
		resolver = resolveOnOwn()
	}
	stop, done := make(chan struct{}), make(chan struct{})
	d.stopDNS = sync.OnceFunc(func() {
		close(stop)
		<-done
		internet.SkipDNSServers(nil)
		if resolver != nil {
			resolver.restore()
		}
	})
	go func() {
		defer close(done)
		ticker := time.NewTicker(5 * time.Second)
		defer ticker.Stop()
		for {
			select {
			case <-ticker.C:
				refresh()
			case <-stop:
				return
			}
		}
	}()
	return nil
}
func (d *packetDevice) Close() error {
	if d.stopDNS != nil {
		d.stopDNS()
	}
	return errors.Join(d.rx.Close(), d.tx.Close())
}

// Discard only consumed bytes before the reader can refill its buffer.
// The remainder may start with half a length prefix or a split payload.
func (d *packetDevice) releaseFrames() {
	if d.frames != nil {
		d.reader.Discard(d.reader.Buffered() - len(d.frames))
		d.frames = nil
	}
}

// ReadPacket lends one frame until the next read. Walk complete frames in
// place, returning to bufio only at a buffer boundary.
func (d *packetDevice) ReadPacket(b []byte) ([]byte, error) {
	if len(d.frames) < 2 {
		d.releaseFrames()
		prefix, err := d.reader.Peek(2)
		if err != nil {
			if len(prefix) > 0 && err == io.EOF {
				err = io.ErrUnexpectedEOF
			}
			return nil, fmt.Errorf("%s frame header: %w", d.rx.Name(), err)
		}
		d.frames, _ = d.reader.Peek(d.reader.Buffered())
	}
	n := int(binary.BigEndian.Uint16(d.frames))
	if n < ipv4HeaderSize || n > len(b) {
		return nil, fmt.Errorf("%s invalid TUN frame length %d", d.rx.Name(), n)
	}
	d.frames = d.frames[2:]
	if n <= len(d.frames) {
		p := d.frames[:n:n]
		d.frames = d.frames[n:]
		return p, nil
	}
	d.releaseFrames()
	if _, err := io.ReadFull(d.reader, b[:n]); err != nil {
		return nil, fmt.Errorf("%s frame payload: %w", d.rx.Name(), err)
	}
	return b[:n:n], nil
}

func (d *packetDevice) WritePacket(header, payload []byte) error {
	n := len(header) + len(payload)
	if n < ipv4HeaderSize || n > 65535 {
		return io.ErrShortBuffer
	}
	d.mu.Lock()
	defer d.mu.Unlock()
	binary.BigEndian.PutUint16(d.frame[:], uint16(n))
	copy(d.frame[2:], header)
	copy(d.frame[2+len(header):], payload)
	_, err := d.tx.Write(d.frame[:2+n])
	return err
}

func tcpBurstLimit(mss int) int {
	return max(mss, min(8*mss, 16<<10))
}

// Send only contiguous bytes already admitted by the TCP window. Bound
// both the bytes and segment count per pipe write so another flow can
// proceed between bursts. Each frame still goes through reply validation.
func (d *packetDevice) writeTCPBurst(header, payload []byte, ipSize, mss int) error {
	d.burstMu.Lock()
	defer d.burstMu.Unlock()
	frames := d.burst[:0]
	seq := binary.BigEndian.Uint32(header[ipSize+4:])
	for len(payload) > 0 {
		n := min(len(payload), mss)
		frames = binary.BigEndian.AppendUint16(frames, uint16(len(header)+n))
		start := len(frames)
		frames = append(frames, header...)
		ip, tcp := frames[start:start+ipSize], frames[start+ipSize:]
		binary.BigEndian.PutUint32(tcp[4:], seq)
		if n < len(payload) {
			tcp[13] &^= tcpPsh
		}
		setIPLength(ip, len(header)+n)
		binary.BigEndian.PutUint16(tcp[16:], transportChecksum(ip, protoTCP, tcp, payload[:n]))
		frames = append(frames, payload[:n]...)
		payload = payload[n:]
		seq += uint32(n)
	}
	d.burst = frames[:0]
	_, err := d.tx.Write(frames)
	return err
}

// This pump owns the Wintun session until process exit. Submit the validated
// frame directly, without taking a per-packet lock against concurrent close.
func submitReply(session wintun.Session, packet []byte) error {
	slot, err := session.AllocateSendPacket(len(packet))
	if err != nil {
		return err
	}
	copy(slot, packet)
	session.SendPacket(slot)
	return nil
}

// Open only the adapter already acquired by the service. In particular, a
// rename or disappearance between these operations must not create a device.
func WayrillRunAdapter(config *Config, index int) error {
	pipe, err := openPacketDevice(config.Name, "WAYRILL_PACKET")
	if err != nil {
		return err
	}
	adapter, err := wintun.OpenAdapter(config.Name)
	if err != nil {
		return err
	}
	device := &WindowsTun{options: config, adapter: adapter, luid: winipcfg.LUID(adapter.LUID()), serviceRoutes: true}
	if actual, err := device.Index(); err != nil || actual != index {
		return fmt.Errorf("owned TUN adapter changed")
	}
	device.session, err = adapter.StartSession(0x800000)
	if err != nil {
		return err
	}
	device.readWait = device.session.ReadWaitEvent()
	if err = device.Start(); err != nil {
		return err
	}
	var replies replyScope
	done := make(chan error, 2)
	// Only process exit releases this session. Closing it concurrently with a
	// blocked pump would unmap the ring while the other pump still uses it.
	go func() { done <- forwardPackets(device, pipe.tx, &replies) }()
	go func() {
		b := make([]byte, 65535)
		var lastRetry time.Time
		dropped := 0
		var lastReport time.Time
		for {
			packet, err := pipe.ReadPacket(b)
			if err != nil {
				done <- err
				return
			}
			if !replies.accept(packet) {
				continue
			}
			err = submitReply(device.session, packet)
			if err == nil {
				continue
			}
			if errors.Is(err, windows.ERROR_BUFFER_OVERFLOW) {
				// AllocateSendPacket failed before submission. Give Windows a
				// chance to drain a burst, but never sleep for every packet
				// when the ring is under sustained pressure.
				if time.Since(lastRetry) >= 10*time.Millisecond {
					lastRetry = time.Now()
					time.Sleep(time.Millisecond)
					err = submitReply(device.session, packet)
				}
				if errors.Is(err, windows.ERROR_BUFFER_OVERFLOW) {
					dropped++
					if time.Since(lastReport) >= 10*time.Second {
						fmt.Fprintln(os.Stderr, "Wintun send ring full, dropped packets since adapter start:", dropped)
						lastReport = time.Now()
					}
					continue
				}
			}
			if err != nil {
				done <- err
				return
			}
		}
	}()
	fmt.Fprintln(os.Stderr, "Wayrill TUN adapter ready")
	err = <-done
	// A warm restart stops the old router first. Hold the adapter and its
	// routes closed to fallback until the service retires our kill-on-close job.
	if errors.Is(err, io.EOF) || errors.Is(err, io.ErrUnexpectedEOF) || errors.Is(err, windows.ERROR_BROKEN_PIPE) || errors.Is(err, windows.ERROR_NO_DATA) {
		for {
			time.Sleep(time.Hour)
		}
	}
	return err
}

// Drain only packets already queued by Wintun. One pipe write per burst
// reduces kernel transitions without adding a timer to low-volume traffic.
func forwardPackets(device *WindowsTun, tx *os.File, replies *replyScope) error {
	const burst = 64 * 1024
	b := make([]byte, burst+2+65535)
	for {
		n := 0
		for n < burst {
			p, err := device.session.ReceivePacket()
			if err == windows.ERROR_NO_MORE_ITEMS {
				break
			}
			if err != nil {
				return err
			}
			if len(p) >= ipv4HeaderSize && len(p) <= 65535 {
				binary.BigEndian.PutUint16(b[n:], uint16(len(p)))
				n += 2
				copy(b[n:], p)
				replies.observe(b[n : n+len(p)])
				n += len(p)
			}
			device.session.ReleaseReceivePacket(p)
		}
		if n == 0 {
			if _, err := windows.WaitForSingleObject(device.readWait, windows.INFINITE); err != nil {
				return err
			}
		} else if _, err := tx.Write(b[:n]); err != nil {
			return err
		}
	}
}
