//go:build windows

package tun

import (
	"container/list"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"strings"
	"sync"
	"time"

	"github.com/xtls/xray-core/common/net"
	"github.com/xtls/xray-core/common/session"
)

type priorityLevel uint8

const (
	background priorityLevel = iota
	normal
	high
)

type priorityClass struct {
	Predicate *int
	Ports     [][2]uint16
}

type priorityPolicy struct {
	UploadBytesPerSecond, DownloadBytesPerSecond int64
	High, Background                             priorityClass
	Sharing                                      string
}

// Predicates refer to the same authenticated little-endian bit numbering as
// processMaskPattern. A NAT identity, shared client or ambiguity is never an app.
func (c priorityClass) matches(mask string) bool {
	if c.Predicate == nil || *c.Predicate < 0 {
		return false
	}
	bit := *c.Predicate
	digit := len(mask) - 1 - bit/4
	if digit < 0 {
		return false
	}
	n := strings.IndexByte("0123456789abcdef", mask[digit])
	return n >= 0 && n&(1<<(bit%4)) != 0
}

type trafficPriority struct {
	portsOnce          sync.Once
	ports              *[1 << 16]priorityLevel
	pacing             [2]pacer
	Rules              priorityPolicy
	Ambiguous          string
	streams, datagrams admission
	dials              pendingDials
}

// Two seconds of uninterrupted starts at the base rate (12 per 50 ms),
// plus headroom for a burst. Quiet workloads retain the full dial timeout.
const backgroundDialLimit = 512

type pendingDials struct {
	mu     sync.Mutex
	active list.List
	ports  portPressure
}

// One launch per routing worker. Both adapters compete for the same setup
// budget per protocol. A TCP backlog must not age UDP ownership proofs.
// No scheduler, timers or extra lookups for an unconfigured graph.
var workerPriority = sync.OnceValues(func() (*trafficPriority, error) {
	raw := os.Getenv("WAYRILL_TUN_PRIORITY")
	if raw == "" {
		return nil, nil
	}
	p := new(trafficPriority)
	if err := json.Unmarshal([]byte(raw), p); err != nil {
		return nil, err
	}
	p.pacing[up].rate = p.Rules.UploadBytesPerSecond
	p.pacing[down].rate = p.Rules.DownloadBytesPerSecond
	p.streams.capacity = [3]int{12, 52, 16}
	p.datagrams.capacity = [3]int{12, 12, 8}
	return p, nil
})

// DNS, DoT and DoQ can block a new connection in any class. HTTPS is
// intentionally not promoted: port 443 does not identify a DoH request.
func dnsPort(port uint16) bool { return port == 53 || port == 853 }

func (p *trafficPriority) level(shared bool, email string, port uint16) priorityLevel {
	if dnsPort(port) {
		return high
	}
	if shared {
		switch p.Rules.Sharing {
		case "high":
			return high
		case "background":
			return background
		}
		return normal
	}
	if strings.HasPrefix(email, "wr-") {
		if mask, _, ok := strings.Cut(email[3:], "-"); ok && mask != p.Ambiguous {
			if p.Rules.High.matches(mask) {
				return high
			}
			if p.Rules.Background.matches(mask) {
				return background
			}
		}
	}
	if len(p.Rules.High.Ports) == 0 && len(p.Rules.Background.Ports) == 0 {
		return normal
	}
	p.portsOnce.Do(p.indexPorts)
	return p.ports[port]
}

// Both adapters use the same immutable policy. Expand the configured
// ranges once, only if a lookup actually needs them. High wins overlaps.
func (p *trafficPriority) indexPorts() {
	p.ports = new([1 << 16]priorityLevel)
	for i := range p.ports {
		p.ports[i] = normal
	}
	fill := func(c priorityClass, level priorityLevel) {
		for _, r := range c.Ports {
			for i := int(r[0]); i <= int(r[1]); i++ {
				p.ports[i] = level
			}
		}
	}
	fill(p.Rules.Background, background)
	fill(p.Rules.High, high)
}

// Reserve a small amount of headroom for higher classes during bursts. The
// common pool grants queued requests 4:2:1, FIFO within each class. A flood of
// high-priority requests cannot monopolize a seat once a lower class queues.
type admission struct {
	mu             sync.Mutex
	capacity, used [3]int
	queues         [3]list.List
	next           [3]int
	load           setupLoad
}

// Feedback changes only the holding time of future Background starts.
// Reservations, FIFO handoffs and outstanding leases never change underneath
// a waiter. Each protocol samples independently, with no idle timer.
type setupLoad struct {
	since                  time.Time
	lookups, slow, delayed int
	percent                int
}

func (a *admission) lookup(elapsed time.Duration, failed bool) {
	a.mu.Lock()
	a.load.lookups++
	// A single batched Windows read can cross the 50 ms diagnostic
	// threshold under ordinary load. Only sustained stalls justify
	// throttling connections which have already passed attribution.
	if failed || elapsed >= 100*time.Millisecond {
		a.load.slow++
	}
	a.mu.Unlock()
}

func (a *admission) hold(now time.Time, base time.Duration) time.Duration {
	a.mu.Lock()
	defer a.mu.Unlock()
	l := &a.load
	age := now.Sub(l.since)
	if l.since.IsZero() || age >= 2*time.Second {
		*l = setupLoad{since: now, percent: 100}
	} else if age >= 500*time.Millisecond {
		speed := l.percent
		switch {
		case l.delayed >= 2 || (l.lookups >= 8 && l.slow*4 >= l.lookups):
			speed = max(80, speed*4/5)
		case l.delayed == 0 && l.slow*10 <= l.lookups && a.queues[background].Len() > 0:
			// Drain a backlog promptly once attribution recovers. A deep
			// queue can otherwise take seconds to reach the offered rate.
			if a.queues[background].Len() >= socketBacklog {
				speed = 200
			} else {
				speed = min(200, speed+10)
			}
		}
		*l = setupLoad{since: now, percent: speed}
	}
	return base * 100 / time.Duration(l.percent)
}

const maxWaitingPerClass = 2048

var serviceOrder = [...]priorityLevel{high, normal, high, background, high, normal, high}

func (a *admission) enter(ctx context.Context, level priorityLevel, counters *admissionStats) (priorityLevel, error) {
	if err := ctx.Err(); err != nil {
		return 0, err
	}
	a.mu.Lock()
	// Use reserved slots first so idle capacity remains available to everyone.
	for i := int(level); i >= 0; i-- {
		if a.used[i] < a.capacity[i] {
			a.used[i]++
			a.mu.Unlock()
			return priorityLevel(i), nil
		}
	}
	q := &a.queues[level]
	if q.Len() >= maxWaitingPerClass {
		a.mu.Unlock()
		count(counters.full, 1)
		return 0, fmt.Errorf("TUN connection queue full")
	}
	ready := make(chan priorityLevel, 1)
	item := q.PushBack(ready)
	started := time.Now()
	count(counters.waiting, 1)
	a.mu.Unlock()
	defer func() {
		elapsed := time.Since(started)
		if level != background && elapsed >= 10*time.Millisecond {
			a.mu.Lock()
			a.load.delayed++
			a.mu.Unlock()
		}
		count(counters.waiting, -1)
		count(counters.queued, 1)
		count(counters.waitMicros, elapsed.Microseconds())
		counters.delay.observe(elapsed)
	}()
	select {
	case slot := <-ready:
		if ctx.Err() != nil {
			a.leave(slot)
			return 0, ctx.Err()
		}
		return slot, nil
	case <-ctx.Done():
		a.mu.Lock()
		q.Remove(item)
		a.mu.Unlock()
		// A concurrent handoff commits under the same lock as removal.
		select {
		case slot := <-ready:
			a.leave(slot)
		default:
		}
		return 0, ctx.Err()
	}
}

func (a *admission) leave(slot priorityLevel) {
	a.mu.Lock()
	defer a.mu.Unlock()
	for range serviceOrder {
		next := a.next[slot]
		a.next[slot] = (next + 1) % len(serviceOrder)
		level := serviceOrder[next]
		if level < slot {
			continue
		}
		q := &a.queues[level]
		if first := q.Front(); first != nil {
			q.Remove(first).(chan priorityLevel) <- slot
			return
		}
	}
	a.used[slot]--
}

// A lease ends at the first TCP reply, UDP route commitment, an earlier
// failure, or a short deadline. An idle server cannot hold a slot indefinitely.
type setupLease struct {
	once    sync.Once
	timer   *time.Timer
	release func()
}

func (l *setupLease) finish() {
	if l != nil {
		l.once.Do(func() {
			if l.timer.Stop() {
				l.release()
			}
		})
	}
}

var errDialRetired = errors.New("TUN background dial retired")

// A FIFO of waiters behind silent peers can outlive the client's timeout.
// Retire the oldest pending connect instead. Only the system dial uses the
// child context, never the stream, another hop or the enclosing dispatch.
func (m *wayrillAttribution) trackDial(ctx context.Context) (context.Context, func(error)) {
	ctx, cancel := context.WithCancelCause(ctx)
	d := &m.priority.dials
	d.mu.Lock()
	if ctx.Err() != nil {
		d.mu.Unlock()
		return ctx, func(error) { cancel(nil) }
	}
	limit := backgroundDialLimit
	if d.ports.occupancy(time.Now()) >= dynamicPorts/2 && d.ports.burst == 0 {
		limit /= 4
	}
	// Shrink gradually when Windows is under port pressure. Retiring the
	// entire excess at once would trigger a burst of client retries.
	var retire [2]func()
	for i := range retire {
		if d.active.Len() < limit {
			break
		}
		retire[i] = d.active.Remove(d.active.Front()).(func())
	}
	item := d.active.PushBack(func() { cancel(errDialRetired) })
	d.mu.Unlock()
	for _, stop := range retire {
		if stop != nil {
			stop()
		}
	}
	return ctx, func(err error) {
		d.mu.Lock()
		d.active.Remove(item)
		d.mu.Unlock()
		// ConnectEx can win a race with retirement. Only count a dial
		// actually cancelled by this budget, never a successful connection.
		if errors.Is(err, context.Canceled) && context.Cause(ctx) == errDialRetired {
			count(m.pressure.classes[background].full, 1)
		}
		cancel(nil)
	}
}

func (m *wayrillAttribution) admit(ctx context.Context, in *session.Inbound, dest net.Destination) (*setupLease, error) {
	p := m.priority
	if p == nil {
		in.WayrillSockets = socketBudgets[normal]
		return nil, nil
	}
	level := p.level(in.WayrillShared, in.User.Email, uint16(dest.Port))
	sockets := socketBudgets[level]
	in.WayrillSockets = sockets
	counters := &m.pressure.classes[level]
	gate, charge := &p.streams, 50*time.Millisecond
	if dest.Network == net.Network_UDP {
		gate, charge = &p.datagrams, 24*time.Millisecond
	}
	slot, err := gate.enter(ctx, level, counters)
	if err != nil {
		return nil, err
	}
	if level == background {
		if err := sockets.waitForCapacity(ctx); err != nil {
			gate.leave(slot)
			return nil, err
		}
	}
	// A burst may have waited seconds. Charge the port budget at handoff,
	// when a connection can actually start, using the latest inventory.
	if level == background && dest.Network == net.Network_TCP && !p.dials.allowStart(time.Now()) {
		gate.leave(slot)
		count(counters.full, 1)
		return nil, fmt.Errorf("TUN background TCP port pressure")
	}
	count(counters.started, 1)
	count(counters.active, 1)
	release := func() {
		count(counters.active, -1)
		gate.leave(slot)
	}
	// A fast failure or immediate UDP dispatch can otherwise release the
	// entire peer burst in one turn. Charge background starts a short
	// slot even on failure. There is no ticker or timer while idle.
	if level == background {
		if dest.Network == net.Network_TCP {
			in.WayrillTrackDial = m.trackDial
		}
		time.AfterFunc(gate.hold(time.Now(), charge), release)
		return nil, nil
	}
	return &setupLease{release: release, timer: time.AfterFunc(200*time.Millisecond, release)}, nil
}
