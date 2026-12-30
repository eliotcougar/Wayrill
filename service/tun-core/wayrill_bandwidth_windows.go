//go:build windows

package tun

import (
	"context"
	"sync"
	"sync/atomic"
	"time"

	"github.com/xtls/xray-core/common/buf"
	"github.com/xtls/xray-core/common/session"
	"github.com/xtls/xray-core/features/stats"
)

// Each direction has one clock shared across both adapters. Advance it by
// serialization time instead of rounding each packet up to a timer tick.
// A late wake can catch up by at most a few milliseconds, even after sleep.
type pacer struct {
	rate  int64
	mu    sync.Mutex
	queue fairQueue
	due   time.Time
	timer *time.Timer
}

func (p *pacer) duration(n int) time.Duration {
	return time.Duration((int64(n)*int64(time.Second) + p.rate - 1) / p.rate)
}

func (p *pacer) charge(now time.Time, n int) {
	if p.due.Before(now.Add(-3 * time.Millisecond)) {
		p.due = now.Add(-3 * time.Millisecond)
	}
	p.due = p.due.Add(p.duration(n))
}

func (p *pacer) wake() {
	p.mu.Lock()
	defer p.mu.Unlock()
	p.timer = nil
	for p.queue.pending > 0 {
		now := time.Now()
		if delay := p.due.Sub(now); delay > 0 {
			p.timer = time.AfterFunc(delay, p.wake)
			return
		}
		r := p.queue.next()
		r.control.observe(now, now.Sub(r.since))
		p.charge(now, r.size)
		close(r.ready)
	}
}

// A single slow turn isn't congestion. Only react after every observed
// turn in this lane has waited over target for a sustained interval.
// Shorten TCP turns without dropping stream data.
type delayControl struct {
	above, last time.Time
	standing    atomic.Bool
}

func (c *delayControl) observe(now time.Time, wait time.Duration) {
	if now.Sub(c.last) > 100*time.Millisecond {
		c.above = time.Time{}
		c.standing.Store(false)
	}
	c.last = now
	if wait <= 15*time.Millisecond {
		c.above = time.Time{}
		c.standing.Store(false)
		return
	}
	if c.above.IsZero() {
		c.above = now
	}
	if now.Sub(c.above) >= 100*time.Millisecond {
		c.standing.Store(true)
	}
}

func (p *pacer) wait(ctx context.Context, level priorityLevel, source int, clock *uint64, n int, stats *bandStats) error {
	if err := ctx.Err(); err != nil {
		return err
	}
	p.mu.Lock()
	now := time.Now()
	control := &p.queue.classes[level].sources[source].delay
	if p.queue.pending == 0 && !now.Before(p.due) {
		p.charge(now, n)
		control.observe(now, 0)
		p.mu.Unlock()
		return nil
	}
	r := &demand{flow: clock, size: n, ready: make(chan struct{}), since: now, control: control}
	lane := p.queue.push(level, source, r)
	count(stats.waiting, 1)
	if p.timer == nil {
		p.timer = time.AfterFunc(p.due.Sub(now), p.wake)
	}
	p.mu.Unlock()
	select {
	case <-r.ready:
	case <-ctx.Done():
		p.mu.Lock()
		p.queue.cancel(lane, r)
		p.mu.Unlock()
	}
	count(stats.waiting, -1)
	count(stats.paced, 1)
	elapsed := time.Since(now)
	count(stats.waitMicros, elapsed.Microseconds())
	stats.delay.observe(elapsed)
	return ctx.Err()
}

type bandStats struct {
	delay                             delayHistogram
	bytes                             [2]stats.Counter
	waiting, paced, waitMicros, drops stats.Counter
}

const (
	up = iota
	down
)

// Keep identity immutable for the lifetime of the route. Full-cone UDP
// aliases may use different destination ports on one verified socket.
type bandwidthFlow struct {
	ctx    context.Context
	meta   *wayrillAttribution
	email  string
	port   uint16
	source int
	level  priorityLevel
	served [2][3]uint64
}

func (m *wayrillAttribution) bandwidth(ctx context.Context, in *session.Inbound, port uint16) *bandwidthFlow {
	if m.priority == nil {
		return nil
	}
	f := &bandwidthFlow{ctx: ctx, meta: m, email: in.User.Email, port: port, level: m.priority.level(in.WayrillShared, in.User.Email, port)}
	if in.WayrillShared {
		f.source = 1
	}
	return f
}

func (f *bandwidthFlow) class(port uint16) priorityLevel {
	if port != f.port {
		return f.meta.priority.level(f.source == 1, f.email, port)
	}
	return f.level
}

func (f *bandwidthFlow) send(dir int, n int, port uint16) error {
	if err := f.pace(dir, n, port); err != nil {
		return err
	}
	f.record(dir, n, port)
	return nil
}

// A pacing grant can outlive the UDP owner or fail at the adapter. Count
// payload only after the datagram has passed those checks.
func (f *bandwidthFlow) record(dir int, n int, port uint16) {
	if f != nil {
		count(f.meta.pressure.band[f.class(port)].bytes[dir], int64(n))
	}
}

func (f *bandwidthFlow) pace(dir int, n int, port uint16) error {
	if f == nil || n == 0 {
		return nil
	}
	if gate := &f.meta.priority.pacing[dir]; gate.rate > 0 {
		level := f.class(port)
		return gate.wait(f.ctx, level, f.source, &f.served[dir][level], n, &f.meta.pressure.band[level])
	}
	return nil
}

func (f *bandwidthFlow) quantum(dir int) int32 {
	if f == nil {
		return 0
	}
	gate := &f.meta.priority.pacing[dir]
	if gate.rate == 0 {
		return 0
	}
	// Target four milliseconds per turn, one under sustained pressure.
	target, ceiling := gate.rate/250, gate.rate/100
	if gate.queue.classes[f.level].sources[f.source].delay.standing.Load() {
		target, ceiling = gate.rate/1000, gate.rate/250
	}
	// Prefer whole buffers only within the turn budget. Otherwise the
	// buffer floor would defeat congestion feedback on slower links.
	return int32(min(32768, max(1, target, min(buf.Size, ceiling))))
}

// Keep Xray's timeout and statistics wrappers on the outside. The TCP
// receive window supplies backpressure; there is no second payload queue.
type pacedReader struct {
	buf.Reader
	flow *bandwidthFlow
}

func (r *pacedReader) ReadMultiBuffer() (buf.MultiBuffer, error) {
	mb, err := r.Reader.ReadMultiBuffer()
	if waitErr := r.flow.send(up, int(mb.Len()), r.flow.port); waitErr != nil {
		buf.ReleaseMulti(mb)
		return nil, waitErr
	}
	return mb, err
}

// Keep setup latency independent of bandwidth limits. Commit all three
// counters per successful chunk, even if the following write fails.
func (w *TCPWriter) WriteMultiBuffer(mb buf.MultiBuffer) error {
	w.setup.finish()
	if !mb.IsEmpty() {
		w.reply.observe()
	}
	if w.flow == nil {
		return w.writeChunk(mb, mb.Len())
	}
	for len(mb) > 0 {
		chunk := mb
		if quantum := w.flow.quantum(down); quantum > 0 {
			// SplitSize copies only an oversized first buffer. Bound that
			// copy even for custom buffers larger than the pool element.
			if mb[0].Len() > quantum {
				quantum = min(quantum, buf.Size)
			}
			mb, chunk = buf.SplitSize(mb, quantum)
		} else {
			mb = nil
		}
		size := int(chunk.Len())
		if err := w.flow.pace(down, size, w.flow.port); err != nil {
			buf.ReleaseMulti(chunk)
			buf.ReleaseMulti(mb)
			return err
		}
		if err := w.writeChunk(chunk, int32(size)); err != nil {
			buf.ReleaseMulti(mb)
			return err
		}
		w.flow.record(down, size, w.flow.port)
	}
	return nil
}
