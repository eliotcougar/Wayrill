package tun

import (
	"bufio"
	"bytes"
	"encoding/binary"
	"errors"
	"io"
	"net/netip"
	"os"
	"strconv"
	"strings"
	"testing"
	"time"

	"github.com/xtls/xray-core/common/buf"
	"golang.org/x/sys/windows"
)

func TestPacketDeviceInheritedHandles(t *testing.T) {
	// Loop the two ends of an anonymous pipe back through the packet framer.
	var rx, tx windows.Handle
	if err := windows.CreatePipe(&rx, &tx, nil, 0); err != nil {
		t.Fatal(err)
	}
	t.Setenv("TEST_PACKET_TX", strconv.FormatUint(uint64(tx), 10))
	t.Setenv("TEST_PACKET_RX", strconv.FormatUint(uint64(rx)+(1<<32), 10))
	if _, err := openPacketDevice("test", "TEST_PACKET"); err == nil {
		t.Fatal("oversized handle was accepted as an inherited pipe")
	}
	t.Setenv("TEST_PACKET_RX", strconv.FormatUint(uint64(rx), 10))
	device, err := openPacketDevice("test", "TEST_PACKET")
	if err != nil {
		t.Fatal(err)
	}
	defer device.Close()
	packet := []byte("packet pipe round trip")
	if err := device.WritePacket(packet, nil); err != nil {
		t.Fatal(err)
	}
	if got, err := device.ReadPacket(make([]byte, 64)); err != nil || !bytes.Equal(got, packet) {
		t.Fatalf("read %q, %v", got, err)
	}
	// A router can exit mid-frame. The adapter must continue to hold its
	// routes on this path even after the diagnostic adds pipe context.
	if _, err := device.tx.Write([]byte{0, 20, 1}); err != nil {
		t.Fatal(err)
	}
	if err := device.tx.Close(); err != nil {
		t.Fatal(err)
	}
	if _, err := device.ReadPacket(make([]byte, 64)); !errors.Is(err, io.ErrUnexpectedEOF) || !strings.Contains(err.Error(), "TEST_PACKET_RX") {
		t.Fatalf("lost packet pipe or retirement cause: %v", err)
	}
}

// A batched frame can be followed by a partial frame in the very same read.
// Consumers may mutate their own bytes but must not overwrite the next frame.
func TestPacketDeviceFrameBoundaries(t *testing.T) {
	sizes := []int{20, 39, 1500, 65535, 23}
	var stream bytes.Buffer
	for _, size := range sizes {
		stream.Write(binary.BigEndian.AppendUint16(nil, uint16(size)))
		stream.Write(bytes.Repeat([]byte{byte(size)}, size))
	}
	stream.WriteByte(0)
	d := &packetDevice{reader: bufio.NewReaderSize(&stream, 128), rx: os.Stdin}
	scratch := make([]byte, 65535)
	for _, size := range sizes {
		p, err := d.ReadPacket(scratch)
		if err != nil || cap(p) != size || !bytes.Equal(p, bytes.Repeat([]byte{byte(size)}, size)) {
			t.Fatalf("frame %d: %d bytes, %v", size, len(p), err)
		}
		clear(p)
	}
	if _, err := d.ReadPacket(scratch); !errors.Is(err, io.ErrUnexpectedEOF) {
		t.Fatalf("truncated header: %v", err)
	}
}

func TestAdapterReplyScope(t *testing.T) {
	for _, pair := range [][2]string{{"10.90.0.1", "198.51.100.7"}, {"fd90::2", "2001:db8::1"}} {
		local, remote := netip.MustParseAddr(pair[0]), netip.MustParseAddr(pair[1])
		frame := func(proto byte, reply bool) []byte {
			a, b := local, remote
			var src, dst uint16 = 50000, 443
			if reply {
				a, b, src, dst = b, a, dst, src
			}
			buf := make([]byte, 64)
			n := putIPHeader(buf, proto, a, b)
			binary.BigEndian.PutUint16(buf[n:], src)
			binary.BigEndian.PutUint16(buf[n+2:], dst)
			setIPLength(buf[:n], n+24)
			return buf[:n+24]
		}
		var r replyScope
		reply := frame(protoTCP, true)
		if r.accept(reply) {
			t.Fatal("accepted unsolicited TCP")
		}
		r.observe(frame(protoTCP, false))
		if !r.accept(reply) || r.accept(append(reply, 0)) {
			t.Fatal("incorrect TCP frame bounds")
		}
		reply[len(reply)-24]++
		if r.accept(reply) {
			t.Fatal("accepted wrong TCP peer")
		}
		r.observe(frame(protoUDP, false))
		reply = frame(protoUDP, true)
		reply[len(reply)-24]++
		if !r.accept(reply) {
			t.Fatal("rejected FullCone response")
		}
		reply[len(reply)-21]++
		if r.accept(reply) {
			t.Fatal("accepted wrong UDP endpoint")
		}
		reply[len(reply)-21]--
		r.order.Front().Value.(*replyEntry).last = time.Now().Add(-time.Hour)
		if r.accept(reply) {
			t.Fatal("accepted expired endpoint")
		}
	}
}

func TestAdapterOnlyAcceptsContiguousReplyFragments(t *testing.T) {
	local, peer := netip.MustParseAddr("10.90.0.1"), netip.MustParseAddr("203.0.113.4")
	var r replyScope
	b := make([]byte, 44)
	putIPHeader(b, protoUDP, local, peer)
	setIPLength(b[:20], len(b))
	binary.BigEndian.PutUint16(b[20:], 50000)
	r.observe(b)
	putIPHeader(b, protoUDP, peer, local)
	setIPLength(b[:20], len(b))
	binary.BigEndian.PutUint16(b[22:], 50000)
	b[7] = 3
	if r.accept(b) {
		t.Fatal("orphan fragment")
	}
	b[6], b[7] = 32, 0
	if !r.accept(b) {
		t.Fatal("authorized first fragment")
	}
	b[6], b[7] = 0, 2
	if r.accept(b) {
		t.Fatal("overlap")
	}
	b[7] = 3
	if !r.accept(b) || r.accept(b) {
		t.Fatal("final fragment must be accepted once")
	}
}

// A wrapper that exposes only the ordinary one-frame writer gives us the
// stack's wire output for the same TCP state without pipe batching.
type singleFrameTun struct{ Tun }

func TestWayrillTCPBurstMatchesIndividualFrames(t *testing.T) {
	for _, pair := range [][2]string{{"192.0.2.7:52120", "203.0.113.5:443"}, {"[fd00::7]:52120", "[2001:db8::5]:443"}} {
		f := flow{src: netip.MustParseAddrPort(pair[0]), dst: netip.MustParseAddrPort(pair[1])}
		payload := make([]byte, 2*buf.Size+173)
		for i := range payload {
			payload[i] = byte(i * 37)
		}
		for _, mss := range []int{tcpSmallest, 1417, 1460, buf.Size} {
			write := func(batch bool) []byte {
				t.Helper()
				file, err := os.CreateTemp(t.TempDir(), "frames")
				if err != nil {
					t.Fatal(err)
				}
				defer file.Close()
				var device Tun = &packetDevice{tx: file}
				if !batch {
					device = singleFrameTun{device}
				}
				c := newTCPConn(&stack{tun: device, mtu: 1500, window: tcpWindow}, f)
				c.armed = true // no retransmission timer in this synchronous capture
				c.cwnd, c.sndWnd, c.mss = tcpWindow, tcpWindow, mss
				c.sndNxt = ^uint32(700) // cross the sequence number boundary
				c.sndUna, c.sndBase = c.sndNxt, c.sndNxt
				c.timedAt = time.Time{}
				if _, err := c.Write(payload); err != nil {
					t.Fatal(err)
				}
				if c.timed != c.sndBase+uint32(mss) {
					t.Fatal("RTT sampling moved past the first segment")
				}
				c.sndUna = c.sndNxt
				c.release()
				if _, err := file.Seek(0, io.SeekStart); err != nil {
					t.Fatal(err)
				}
				data, err := io.ReadAll(file)
				if err != nil || len(data) <= len(payload) {
					t.Fatalf("incomplete TCP capture: %d bytes, %v", len(data), err)
				}
				return data
			}
			if !bytes.Equal(write(true), write(false)) {
				t.Fatalf("frame bytes changed for %s, MSS %d", pair[0], mss)
			}
		}
	}
}
