//go:build windows

package tun

import (
	"sync"
	"time"

	"github.com/xtls/xray-core/common/session"
	"github.com/xtls/xray-core/features/stats"
)

// One set of distributions per adapter and priority, never per destination.
// DNS is a subset of route selection. Dials count attempts, including retries.
type tcpTimings struct {
	identify, admit, sniff, route, dns, dial, failed, reply delayHistogram
	dnsErrors                                               stats.Counter
}

func (p *trafficPriority) measuresTCP(shared bool, level priorityLevel) bool {
	if p == nil {
		return level == normal
	}
	return !shared || level == p.level(true, "", 0)
}

func (m *tcpTimings) register(counter func(string) stats.Counter, prefix string, local bool) {
	if local {
		m.identify.register(counter, prefix+"Identify")
	}
	m.admit.register(counter, prefix+"Setup")
	m.sniff.register(counter, prefix+"Sniff")
	m.route.register(counter, prefix+"Route")
	m.dns.register(counter, prefix+"Dns")
	m.dnsErrors = counter(prefix + "DnsErrors")
	m.dial.register(counter, prefix+"Dial")
	m.failed.register(counter, prefix+"Failed")
	m.reply.register(counter, prefix+"Reply")
}

func (m *tcpTimings) ObserveTCP(stage session.WayrillTCPStage, elapsed time.Duration, err error) {
	switch stage {
	case session.WayrillSniff:
		m.sniff.observe(elapsed)
	case session.WayrillRoute:
		m.route.observe(elapsed)
	case session.WayrillDNS:
		m.dns.observe(elapsed)
		if err != nil {
			count(m.dnsErrors, 1)
		}
	case session.WayrillDial:
		if err != nil {
			m.failed.observe(elapsed)
		} else {
			m.dial.observe(elapsed)
		}
	}
}

// The setup lease can expire before the server answers. Keep first-reply
// timing independent of both its deadline and the background slot hold.
type firstTCPReply struct {
	once  sync.Once
	start time.Time
	delay *delayHistogram
}

func (r *firstTCPReply) observe() {
	if r.delay != nil {
		r.once.Do(func() { r.delay.observe(time.Since(r.start)) })
	}
}

func (m *wayrillAttribution) observeSetup(in *session.Inbound, flow *bandwidthFlow, start, identified time.Time, reply *firstTCPReply) {
	level := normal
	if flow != nil {
		level = flow.level
	}
	t := &m.pressure.tcp[level]
	if t.reply[0] == nil || start.IsZero() {
		return
	}
	if m.endpoint != "" && !in.WayrillShared {
		t.identify.observe(identified.Sub(start))
	}
	t.admit.observe(time.Since(identified))
	in.WayrillTCP = t
	reply.start, reply.delay = start, &t.reply
}
