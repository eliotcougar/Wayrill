//go:build windows

package tun

import (
	"container/heap"
	"time"
)

// Virtual service is measured in bytes. First divide capacity 4:2:1 between
// active classes, then equally between local and shared traffic in that
// class. Inside a source the least served ready flow goes next. An idle
// participant rejoins at the current clock, never with banked credit.
type fairQueue struct {
	classes [3]bandClass
	clock   uint64
	pending int
}

type bandClass struct {
	sources        [2]bandSource
	service, clock uint64
}
type bandSource struct {
	delay          delayControl
	service, clock uint64
	ready          demandHeap
}

// One demand per blocked reader or writer. Payload stays with its caller.
type demand struct {
	since   time.Time
	control *delayControl
	flow    *uint64
	start   uint64
	size    int
	index   int
	ready   chan struct{}
}
type demandHeap []*demand

func (h demandHeap) Len() int { return len(h) }
func (h demandHeap) Less(i, j int) bool {
	if h[i].start == h[j].start {
		return h[i].since.Before(h[j].since)
	}
	return h[i].start < h[j].start
}
func (h demandHeap) Swap(i, j int) {
	h[i], h[j] = h[j], h[i]
	h[i].index = i
	h[j].index = j
}
func (h *demandHeap) Push(x any) {
	r := x.(*demand)
	r.index = len(*h)
	*h = append(*h, r)
}
func (h *demandHeap) Pop() any {
	n := len(*h) - 1
	r := (*h)[n]
	(*h)[n] = nil
	*h = (*h)[:n]
	r.index = -1
	return r
}

func (c *bandClass) active() bool { return len(c.sources[0].ready)+len(c.sources[1].ready) > 0 }

func (q *fairQueue) push(level priorityLevel, source int, r *demand) *bandSource {
	c := &q.classes[level]
	if !c.active() {
		c.service = max(c.service, q.clock)
	}
	s := &c.sources[source]
	if len(s.ready) == 0 {
		s.service = max(s.service, c.clock)
	}
	r.start = max(*r.flow, s.clock)
	heap.Push(&s.ready, r)
	q.pending++
	return s
}

func (q *fairQueue) cancel(s *bandSource, r *demand) {
	if r.index >= 0 {
		heap.Remove(&s.ready, r.index)
		q.pending--
	}
}

// Charge only committed grants. If everyone else is idle, a single flow
// borrows the entire link without waiting out anyone else's share.
func (q *fairQueue) next() *demand {
	var c *bandClass
	var level int
	for i := int(high); i >= 0; i-- {
		candidate := &q.classes[i]
		if candidate.active() && (c == nil || candidate.service < c.service) {
			c, level = candidate, i
		}
	}
	local, shared := &c.sources[0], &c.sources[1]
	s := local
	if len(local.ready) == 0 || len(shared.ready) > 0 && shared.service < local.service {
		s = shared
	}
	r := heap.Pop(&s.ready).(*demand)
	q.pending--
	n := uint64(r.size)
	q.clock = c.service
	c.service += n << (int(high) - level)
	c.clock = s.service
	s.service += n
	*r.flow = r.start + n
	s.clock = *r.flow
	if len(s.ready) > 0 {
		s.clock = min(s.clock, s.ready[0].start)
	}
	return r
}
