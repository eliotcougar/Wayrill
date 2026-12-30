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

type portInventory struct {
	used, live portSet
}

func (s *portInventory) add(port uint16, state uint32) {
	const timeWait = 11 // MIB_TCP_STATE_TIME_WAIT
	s.used.add(port)
	if state != timeWait {
		s.live.add(port)
	}
}

// MIB_TCPTABLE and MIB_TCP6TABLE start with a DWORD row count. Both
// store the local port in network byte order in the low half of a DWORD.
func (s *portInventory) read(table *windows.LazyProc, stride, localPort int) bool {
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
			return false
		}
		for i := range int(data[0]) {
			row := data[1+i*stride:]
			s.add(bits.ReverseBytes16(uint16(row[localPort])), row[0])
		}
		return true
	}
	return false
}

func (s *portSet) count() int {
	n := 0
	for _, word := range s {
		n += bits.OnesCount64(word)
	}
	return n
}

func occupiedTCPPorts() (used, live int) {
	var ports portInventory
	v4 := ports.read(tcp4Table, 5, 2)
	v6 := ports.read(tcp6Table, 13, 6)
	used = ports.used.count()
	if !v4 || !v6 {
		return used, used // No extra burst allowance on an incomplete inventory.
	}
	return used, ports.live.count()
}

// Protected by pendingDials.mu. No polling when idle, no inventory read
// on the caller's path and no reliance on a stale sample after resume.
type portPressure struct {
	window, sampled, next           time.Time
	starts, used, burst, duringRead int
	reading                         bool
}

func (p *portPressure) occupancy(now time.Time) int {
	if now.Sub(p.sampled) > 5*time.Second {
		return 0
	}
	return p.used
}

// TIME_WAIT still consumes a port. When most of the crowding is from
// finished connections, spend only half the measured free space above
// a 2,048-port reserve. This budgets for both ends of a captured start.
// Charge starts that raced the scan and never refill from a stale sample.
func (p *portPressure) observe(now time.Time, used, live int) {
	p.sampled, p.used, p.reading = now, used, false
	p.burst = 0
	if live < dynamicPorts/4 {
		p.burst = max(0, (dynamicPorts-used-dynamicPorts/8)/2-p.duringRead)
	}
	p.duringRead = 0
}

func (d *pendingDials) allowStart(now time.Time) bool {
	d.mu.Lock()
	defer d.mu.Unlock()
	p := &d.ports
	if now.Sub(p.window) >= 2*time.Second {
		p.window, p.starts = now, 0
	}
	p.starts++
	// A burst against a crowded table can consume its allowance before
	// the ordinary sample. Recheck while it is still spending credits so
	// released ports can be used without borrowing from the reserve.
	interval := 2 * time.Second
	if p.used >= dynamicPorts*3/4 && p.burst > 0 {
		interval = 500 * time.Millisecond
	}
	if p.starts >= 16 && !p.reading && now.Sub(p.sampled) >= interval {
		p.reading = true
		go func() {
			used, live := occupiedTCPPorts()
			d.mu.Lock()
			p.observe(now, used, live)
			d.mu.Unlock()
		}()
	}
	// Under severe pressure leave headroom for other traffic.
	// Let Background make progress without building a long queue.
	if p.occupancy(now) >= dynamicPorts*3/4 && p.burst == 0 {
		if now.Before(p.next) {
			return false
		}
		p.next = now.Add(time.Second / 16)
	}
	if p.burst > 0 {
		p.burst--
	}
	if p.reading {
		p.duringRead++
	}
	return true
}
