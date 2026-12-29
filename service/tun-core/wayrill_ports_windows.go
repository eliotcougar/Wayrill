//go:build windows

package tun

import (
	"math/bits"
	"time"
	"unsafe"

	"golang.org/x/sys/windows"
)

// Count distinct ports, not connections. Thousands of TIME_WAIT entries
// on the attribution listener can represent just one local port. Windows
// permits custom ranges, so crowding in the default range is a pressure
// signal, never proof that a particular bind is available or impossible.
const dynamicPorts = 1 << 14

type portSet [dynamicPorts / 64]uint64

func (s *portSet) add(port uint16) {
	const first = 65536 - dynamicPorts
	if port >= first {
		n := port - first
		s[n/64] |= 1 << (n % 64)
	}
}

var (
	tcp4Table = wayrillIPHelper.NewProc("GetTcpTable")
	tcp6Table = wayrillIPHelper.NewProc("GetTcp6Table")
)

// MIB_TCPTABLE and MIB_TCP6TABLE start with a DWORD row count. Both
// store the local port in network byte order in the low half of a DWORD.
func (s *portSet) read(table *windows.LazyProc, stride, localPort int) {
	var size uint32
	var data []uint32
	for range 3 {
		var buf *uint32
		if len(data) > 0 {
			buf = &data[0]
		}
		// Both buffers live through this synchronous IP Helper call.
		rc, _, _ := table.Call(uintptr(unsafe.Pointer(buf)), uintptr(unsafe.Pointer(&size)), 0)
		if rc == uintptr(windows.ERROR_INSUFFICIENT_BUFFER) && size <= 16<<20 {
			// Allow the table to grow between the size query and the read.
			data = make([]uint32, int(size)/4+64*stride)
			size = uint32(len(data) * 4)
			continue
		}
		if rc != 0 || len(data) == 0 || int(data[0]) > (len(data)-1)/stride {
			return
		}
		for i := range int(data[0]) {
			s.add(bits.ReverseBytes16(uint16(data[1+i*stride+localPort])))
		}
		return
	}
}

func occupiedTCPPorts() int {
	var used portSet
	used.read(tcp4Table, 5, 2)
	used.read(tcp6Table, 13, 6)
	n := 0
	for _, word := range used {
		n += bits.OnesCount64(word)
	}
	return n
}

// Protected by pendingDials.mu. No polling when idle, no inventory read
// on the caller's path and no reliance on a stale sample after resume.
type portPressure struct {
	window, sampled, next time.Time
	starts, used          int
	reading               bool
}

func (p *portPressure) occupancy(now time.Time) int {
	if now.Sub(p.sampled) > 5*time.Second {
		return 0
	}
	return p.used
}

func (d *pendingDials) allowStart(now time.Time) bool {
	d.mu.Lock()
	defer d.mu.Unlock()
	p := &d.ports
	if now.Sub(p.window) >= 2*time.Second {
		p.window, p.starts = now, 0
	}
	p.starts++
	if p.starts >= 16 && !p.reading && now.Sub(p.sampled) >= 2*time.Second {
		p.reading = true
		go func() {
			used := occupiedTCPPorts()
			d.mu.Lock()
			p.used, p.sampled, p.reading = used, now, false
			d.mu.Unlock()
		}()
	}
	// Under severe pressure leave headroom for other traffic.
	// Let Background make progress without building a long queue.
	if p.occupancy(now) >= dynamicPorts*3/4 {
		if now.Before(p.next) {
			return false
		}
		p.next = now.Add(time.Second / 16)
	}
	return true
}
