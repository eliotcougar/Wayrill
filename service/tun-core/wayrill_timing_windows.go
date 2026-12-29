//go:build windows

package tun

import (
	"context"
	"errors"
	"net"
	"strconv"
	"sync"
	"sync/atomic"
	"time"

	"github.com/xtls/xray-core/common/session"
)

// Keep the buckets, sum and error count in one snapshot. In particular, a
// reset between two concurrent attempts must not pair a time with the wrong
// denominator. No per-socket samples or labels are retained.
type tcpDelay struct {
	mu               sync.Mutex
	buckets          [len(delayBounds) + 1]int64
	micros, failures int64
	remainder        time.Duration
}

func (d *tcpDelay) observe(elapsed time.Duration, failed bool) {
	i := delayBucket(elapsed)
	d.mu.Lock()
	d.buckets[i]++
	elapsed += d.remainder
	d.micros += elapsed.Microseconds()
	d.remainder = elapsed % time.Microsecond
	if failed {
		d.failures++
	}
	d.mu.Unlock()
}

func (d *tcpDelay) appendTo(row map[string]int64, name string) {
	d.mu.Lock()
	buckets, micros, failures := d.buckets, d.micros, d.failures
	d.mu.Unlock()
	// Emit only populated buckets. Preserve the upper bound of the last
	// finite bucket whenever the open tail is present.
	used := false
	for i, n := range buckets {
		if n == 0 {
			continue
		}
		used = true
		if i == len(delayBounds) {
			row[name+"MsOverflow"] = n
			row[name+"Ms"+strconv.Itoa(delayBounds[i-1])] = buckets[i-1]
		} else {
			row[name+"Ms"+strconv.Itoa(delayBounds[i])] = n
		}
	}
	if used {
		row[name+"Micros"] = micros
	}
	if failures != 0 {
		row[name+"Errors"] = failures
	}
}

type tcpTimings struct {
	identify, admit, sniff, route, dns, dial, failed, cancelled, timeout, reply tcpDelay
}

func (m *tcpTimings) appendTo(row map[string]int64, prefix string) {
	m.identify.appendTo(row, prefix+"Identify")
	m.admit.appendTo(row, prefix+"Setup")
	m.sniff.appendTo(row, prefix+"Sniff")
	m.route.appendTo(row, prefix+"Route")
	m.dns.appendTo(row, prefix+"Dns")
	m.dial.appendTo(row, prefix+"Dial")
	m.failed.appendTo(row, prefix+"Failed")
	m.timeout.appendTo(row, prefix+"Timeout")
	m.cancelled.appendTo(row, prefix+"Cancelled")
	m.reply.appendTo(row, prefix+"Reply")
}

func (p *trafficPriority) measuresTCP(shared bool, level priorityLevel) bool {
	if p == nil {
		return level == normal
	}
	return !shared || level == high || level == p.level(true, "", 0)
}

func (m *tcpTimings) ObserveTCP(stage session.WayrillTCPStage, elapsed time.Duration, err error) {
	switch stage {
	case session.WayrillSniff:
		m.sniff.observe(elapsed, false)
	case session.WayrillRoute:
		m.route.observe(elapsed, false)
	case session.WayrillDNS:
		m.dns.observe(elapsed, err != nil)
	case session.WayrillDial:
		switch {
		case err == nil:
			m.dial.observe(elapsed, false)
		case errors.Is(err, context.Canceled):
			m.cancelled.observe(elapsed, false)
		case dialTimedOut(err):
			m.timeout.observe(elapsed, false)
		default:
			m.failed.observe(elapsed, false)
		}
	}
}

func dialTimedOut(err error) bool {
	networkError, ok := errors.AsType[net.Error](err)
	return (ok && networkError.Timeout()) || errors.Is(err, context.DeadlineExceeded)
}

// The setup lease can expire before the server answers. Keep first-reply
// timing independent of both its deadline and the background slot hold.
type firstTCPReply struct {
	seen  atomic.Bool
	start time.Time
	delay *tcpDelay
}

func (r *firstTCPReply) observe() {
	if r.delay != nil && !r.seen.Load() && r.seen.CompareAndSwap(false, true) {
		r.delay.observe(time.Since(r.start), false)
	}
}

func (m *wayrillAttribution) observeSetup(in *session.Inbound, flow *bandwidthFlow, start, identified time.Time, reply *firstTCPReply) {
	level := normal
	if flow != nil {
		level = flow.level
	}
	t := m.pressure.tcp[level]
	if t == nil || start.IsZero() {
		return
	}
	if m.endpoint != "" && !in.WayrillShared {
		t.identify.observe(identified.Sub(start), false)
	}
	t.admit.observe(time.Since(identified), false)
	in.WayrillTCP = t
	reply.start, reply.delay = start, &t.reply
}
