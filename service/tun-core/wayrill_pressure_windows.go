//go:build windows

package tun

import (
	"strconv"
	"time"

	"github.com/xtls/xray-core/features/stats"
)

// Counters belong to the existing authenticated metrics endpoint. They never
// own queue capacity: reading or resetting statistics cannot change admission.
type admissionStats struct {
	started, active, waiting, queued, waitMicros, full stats.Counter
	delay                                              delayHistogram
}

const slowLookup = 50 * time.Millisecond

// Disjoint buckets keep observation to one atomic increment. Bounds travel
// with the counters so readers need no copy of the bucket layout.
var delayBounds = [...]int{1, 4, 8, 16, 32, 50, 100, 200, 500, 1000, 2000, 5000, 10000, 20000}

type delayHistogram [len(delayBounds) + 1]stats.Counter

func (h *delayHistogram) register(counter func(string) stats.Counter, name string) {
	for i, upper := range delayBounds {
		h[i] = counter(name + "Ms" + strconv.Itoa(upper))
	}
	h[len(delayBounds)] = counter(name + "MsOverflow")
}
func (h *delayHistogram) observe(elapsed time.Duration) {
	if h[0] == nil {
		return
	}
	count(h[delayBucket(elapsed)], 1)
}
func delayBucket(elapsed time.Duration) int {
	for i, upper := range delayBounds {
		if elapsed <= time.Duration(upper)*time.Millisecond {
			return i
		}
	}
	return len(delayBounds)
}

type flowPressure struct {
	tcp                                                   [3]*tcpTimings
	lookupDelay                                           delayHistogram
	band                                                  [3]bandStats
	lookupQueue                                           admissionStats
	classes                                               [3]admissionStats
	lookups, waiting, lookupMicros, slow, rejected        stats.Counter
	udpPending, udpBytes, udpOverflow, udpLimit, udpStale stats.Counter
}

func (p *flowPressure) register(manager stats.Manager, shared bool, priority *trafficPriority) {
	scope := "host"
	if shared {
		scope = "sharing"
	}
	counter := func(name string) stats.Counter {
		c, _ := manager.GetOrRegisterCounter("pressure>>>" + scope + ">>>setup>>>" + name)
		return c
	}
	if priority != nil {
		count(counter("priorityEnabled"), 1)
		count(counter("uploadLimit"), priority.pacing[up].rate)
		count(counter("downloadLimit"), priority.pacing[down].rate)
	}
	names := [...]string{"background", "normal", "high", "observer"}
	for i, name := range names {
		stats := &p.lookupQueue
		if i < 3 {
			stats = &p.classes[i]
			if priority.measuresTCP(shared, priorityLevel(i)) {
				p.tcp[i] = new(tcpTimings)
			}
			b := &p.band[i]
			if priority != nil {
				stats.delay.register(counter, name+"Wait")
				if priority.pacing[up].rate > 0 || priority.pacing[down].rate > 0 {
					b.delay.register(counter, name+"Pace")
				}
			}
			b.bytes[up] = counter(name + "Upload")
			b.bytes[down] = counter(name + "Download")
			b.waiting = counter(name + "Backlog")
			b.paced = counter(name + "Paced")
			b.waitMicros = counter(name + "PaceMicros")
			b.drops = counter(name + "LateDrops")
			stats.started = counter(name + "Started")
			stats.active = counter(name + "Active")
		}
		stats.waiting = counter(name + "Waiting")
		stats.queued = counter(name + "Queued")
		stats.waitMicros = counter(name + "WaitMicros")
		stats.full = counter(name + "Rejected")
	}
	if reporter, ok := manager.(interface {
		RegisterWayrillTimings(string, func(map[string]int64))
	}); ok {
		timings := p.tcp
		reporter.RegisterWayrillTimings(scope, func(row map[string]int64) {
			for i, t := range timings {
				if t != nil {
					t.appendTo(row, names[i]+"Tcp")
				}
			}
		})
	}
	if !shared {
		p.lookupDelay.register(counter, "lookup")
	}
	p.lookups = counter("lookups")
	p.waiting = counter("identifying")
	p.lookupMicros = counter("lookupMicros")
	p.slow = counter("lookupsOver50ms")
	p.rejected = counter("lookupErrors")
	p.udpPending = counter("udpPending")
	p.udpBytes = counter("udpQueuedBytes")
	p.udpOverflow = counter("udpQueueDrops")
	p.udpLimit = counter("udpCapacityDrops")
	p.udpStale = counter("udpStaleDrops")
}

func count(c stats.Counter, n int64) {
	if c != nil {
		c.Add(n)
	}
}

func (p *flowPressure) observed(elapsed time.Duration, err error) {
	p.lookupDelay.observe(elapsed)
	count(p.waiting, -1)
	count(p.lookups, 1)
	count(p.lookupMicros, elapsed.Microseconds())
	if elapsed >= slowLookup {
		count(p.slow, 1)
	}
	if err != nil {
		count(p.rejected, 1)
	}
}
