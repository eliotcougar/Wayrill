//go:build windows

package tun

import (
	"context"
	"errors"
	"fmt"
	"testing"
	"testing/synctest"
	"time"

	"github.com/xtls/xray-core/app/stats"
	"github.com/xtls/xray-core/common/buf"
	"github.com/xtls/xray-core/common/net"
	"github.com/xtls/xray-core/common/protocol"
	"github.com/xtls/xray-core/common/session"
)

func TestWayrillPriorityMatchesVerifiedBitsBeforePorts(t *testing.T) {
	highBit, lowBit := 5, 0
	p := trafficPriority{Rules: priorityPolicy{High: priorityClass{&highBit, [][2]uint16{{443, 443}}}, Background: priorityClass{&lowBit, [][2]uint16{{8000, 8099}}}, Sharing: "high"}, Ambiguous: "ff"}
	for _, tc := range []struct {
		shared bool
		email  string
		port   uint16
		want   priorityLevel
	}{
		{false, "wr-20-auth", 8099, high}, {false, "wr-01-auth", 443, background},
		{false, "wr-21-auth", 80, high}, {true, "wr-ics6", 8000, high}, {true, "", 8000, high},
		{false, "wr-ff-auth", 80, normal}, {false, "wr-nat", 8000, background}, {false, "", 443, high},
	} {
		if got := p.level(tc.shared, tc.email, tc.port); got != tc.want {
			t.Errorf("%+v: got %d", tc, got)
		}
	}
}

func TestWayrillDNSPriority(t *testing.T) {
	p := &trafficPriority{Rules: priorityPolicy{Sharing: "background", Background: priorityClass{Ports: [][2]uint16{{1, 65535}}}}}
	p.streams.capacity = [3]int{1, 1, 1}
	m := wayrillAttribution{priority: p}
	for _, shared := range []bool{false, true} {
		in := &session.Inbound{User: &protocol.MemoryUser{}, WayrillShared: shared}
		flow := m.bandwidth(t.Context(), in, 443)
		if flow.level != background || flow.class(53) != high || flow.class(853) != high || !p.measuresTCP(shared, high) {
			t.Fatal("wrong DNS alias or timing class", shared)
		}
		lease, err := m.admit(t.Context(), in, net.TCPDestination(net.LocalHostIP, 53))
		if err != nil {
			t.Fatal(err)
		}
		lease.finish()
		if in.WayrillTrackDial != nil {
			t.Fatal("DNS dial entered background cancellation pool")
		}
	}
}

func TestWayrillAdmissionFairCancellationAndExpiry(t *testing.T) {
	synctest.Test(t, func(t *testing.T) {
		a := admission{capacity: [3]int{1, 0, 1}}
		var counters admissionStats
		ctx := context.Background()
		hold := func(level priorityLevel) priorityLevel {
			slot, err := a.enter(ctx, level, &counters)
			if err != nil {
				t.Fatal(err)
			}
			return slot
		}
		common := hold(background)
		reserve := hold(high)
		type grant struct {
			level, slot priorityLevel
			err         error
		}
		results := make(chan grant, 12)
		wait := func(ctx context.Context, level priorityLevel) {
			go func() { slot, err := a.enter(ctx, level, &counters); results <- grant{level, slot, err} }()
		}
		cancelCtx, cancel := context.WithCancel(ctx)
		wait(cancelCtx, high)
		synctest.Wait()
		cancel()
		if got := <-results; got.err == nil {
			t.Fatal("cancelled request acquired a slot")
		}
		for range 7 {
			wait(ctx, high)
		}
		wait(ctx, normal)
		wait(ctx, background)
		synctest.Wait()
		var served [3]int
		for i := 0; i < 9; i++ {
			a.leave(common)
			next := <-results
			if next.err != nil || next.slot != common {
				t.Fatal(next)
			}
			served[next.level]++
			if i == 6 && (served[normal] == 0 || served[background] == 0) {
				t.Fatal("starved class", served)
			}
		}
		a.leave(common)
		a.leave(reserve)
		if a.used != [3]int{} {
			t.Fatal("leaked slot", a.used)
		}

		policy := new(trafficPriority)
		policy.streams.capacity[0] = 1
		m := wayrillAttribution{priority: policy}
		burst := func() *setupLease {
			lease, err := m.admit(ctx, &session.Inbound{User: &protocol.MemoryUser{}}, net.Destination{})
			if err != nil {
				t.Fatal(err)
			}
			return lease
		}
		first := burst()
		time.Sleep(time.Second)
		synctest.Wait()
		second := burst()
		first.finish()
		if policy.streams.used[0] != 1 {
			t.Fatal("late release took a different flow's slot")
		}
		second.finish()
		time.Sleep(time.Second)
		synctest.Wait()
		if policy.streams.used[0] != 0 {
			t.Fatal("double release")
		}
	})
}

func TestWayrillBackgroundBurstsYieldToInteractiveTraffic(t *testing.T) {
	synctest.Test(t, func(t *testing.T) {
		p := new(trafficPriority)
		p.streams.capacity = [3]int{1, 1, 1}
		p.datagrams.capacity = [3]int{1, 1, 1}
		p.Rules.Background.Ports = [][2]uint16{{5000, 5000}}
		p.Rules.Sharing = "high"
		m := wayrillAttribution{priority: p}
		start := func(shared bool) error {
			lease, err := m.admit(context.Background(), &session.Inbound{User: &protocol.MemoryUser{}, WayrillShared: shared}, net.Destination{Port: 5000})
			lease.finish()
			return err
		}
		if err := start(false); err != nil {
			t.Fatal(err)
		}
		done := make(chan error, 1)
		go func() { done <- start(false) }()
		synctest.Wait()
		if len(done) != 0 {
			t.Fatal("instant dispatch released a peer burst")
		}
		if _, err := m.admit(context.Background(), &session.Inbound{User: &protocol.MemoryUser{}}, net.Destination{Network: net.Network_UDP, Port: 5000}); err != nil {
			t.Fatal(err)
		}
		if err := start(true); err != nil {
			t.Fatal(err)
		}
		if len(done) != 0 {
			t.Fatal("shared connection waited behind background peers")
		}
		if err := <-done; err != nil {
			t.Fatal(err)
		}
		time.Sleep(time.Second)
		synctest.Wait()
		if p.streams.used != [3]int{} || p.datagrams.used != [3]int{} {
			t.Fatal("leaked setup credit")
		}
	})
}

func TestWayrillBackgroundDialPressure(t *testing.T) {
	p := new(trafficPriority)
	p.streams.capacity = [3]int{1, 1, 1}
	p.Rules.Background.Ports = [][2]uint16{{443, 443}}
	p.Rules.Sharing = "high"
	host, shared := wayrillAttribution{priority: p}, wayrillAttribution{priority: p}
	dest := net.TCPDestination(net.LocalHostIP, 443)
	start := func(m *wayrillAttribution, sharing bool) *session.Inbound {
		in := &session.Inbound{User: &protocol.MemoryUser{}, WayrillShared: sharing}
		lease, err := m.admit(t.Context(), in, dest)
		if err != nil {
			t.Fatal(err)
		}
		lease.finish()
		return in
	}
	peer := start(&host, false)
	if peer.WayrillTrackDial == nil || start(&shared, true).WayrillTrackDial != nil {
		t.Fatal("background port rule did not respect the ICS priority")
	}
	oldest, finish := peer.WayrillTrackDial(t.Context())
	for i := 1; i < backgroundDialLimit; i++ {
		_, done := peer.WayrillTrackDial(t.Context())
		defer done()
	}
	// A cancelled caller must not evict a live attempt.
	cancelled, cancel := context.WithCancel(t.Context())
	cancel()
	_, done := peer.WayrillTrackDial(cancelled)
	done()
	if oldest.Err() != nil {
		t.Fatal("retired a connect before reaching the limit")
	}
	// Saturation crosses adapters. Finishing the evicted attempt must not
	// remove its replacement, and neither operation cancels the parent.
	next, release := shared.trackDial(t.Context())
	finish()
	if oldest.Err() == nil || next.Err() != nil || t.Context().Err() != nil || p.dials.active.Len() != backgroundDialLimit {
		t.Fatal("incorrect connect retirement")
	}
	release()
	if p.dials.active.Len() != backgroundDialLimit-1 {
		t.Fatal("completed dial retained a slot")
	}
}

func TestWayrillPortPressure(t *testing.T) {
	p := new(trafficPriority)
	p.streams.capacity = [3]int{1, 1, 1}
	p.Rules.Background.Ports = [][2]uint16{{443, 443}}
	p.Rules.Sharing = "high"
	m := wayrillAttribution{priority: p}
	now := time.Now()
	p.dials.ports = portPressure{sampled: now, used: dynamicPorts * 3 / 4}
	if !p.dials.allowStart(now) || p.dials.allowStart(now) || !p.dials.allowStart(now.Add(time.Second)) {
		t.Fatal("severe port pressure must slow new background attempts without stopping them")
	}
	shared := &session.Inbound{User: &protocol.MemoryUser{}, WayrillShared: true}
	lease, err := m.admit(t.Context(), shared, net.TCPDestination(net.LocalHostIP, 443))
	if err != nil {
		t.Fatalf("High ICS connection throttled by port pressure: %v", err)
	}
	lease.finish()
	oldest, done := m.trackDial(t.Context())
	defer done()
	for range backgroundDialLimit / 4 {
		_, done := m.trackDial(t.Context())
		defer done()
	}
	if oldest.Err() == nil {
		t.Fatal("pressure did not reclaim pending dials")
	}
	p.dials.ports.sampled = now.Add(-time.Minute)
	if !p.dials.allowStart(now) || !p.dials.allowStart(now) {
		t.Fatal("stale pressure throttled new starts")
	}
}

func TestWayrillQueuePressureTracksHandoffAndDrain(t *testing.T) {
	m := new(wayrillAttribution)
	size, drops := new(stats.Counter), new(stats.Counter)
	m.pressure.udpBytes = size
	m.pressure.udpOverflow = drops
	flows := &wayrillUDPFlows{metadata: m}
	first, second := flows.newPendingQueue(), flows.newPendingQueue()
	first.limit = 1
	pushWayrillPacket(first, buf.New())
	pushWayrillPacket(first, buf.New())
	before := size.Value()
	first.moveWayrillPackets(second)
	if size.Value() != before || before == 0 || drops.Value() != 1 {
		t.Fatal("handoff counted twice or missed overflow")
	}
	second.moveWayrillPackets(nil)
	if size.Value() != 0 || flows.queuedBytes.Load() != 0 {
		t.Fatal("queue credit leaked")
	}
}

func TestWayrillTCPStageIsolation(t *testing.T) {
	m := new(wayrillAttribution)
	sm, err := stats.NewManager(t.Context(), nil)
	if err != nil {
		t.Fatal(err)
	}
	p := new(trafficPriority)
	p.Rules.Sharing = "high"
	m.pressure.register(sm, true, p)
	synctest.Test(t, func(t *testing.T) {
		in := &session.Inbound{WayrillShared: true}
		w := new(TCPWriter)
		now := time.Now()
		m.observeSetup(in, &bandwidthFlow{level: high}, now, now, &w.reply)
		attempt := in.TimeTCP(session.WayrillDial)
		time.Sleep(3 * time.Second)
		attempt.End(context.Canceled)
		in.TimeTCP(session.WayrillDial).End(nil)
		w.reply.observe()
		w.reply.observe()
		in.WayrillTCP.ObserveTCP(session.WayrillDial, 16*time.Second, fmt.Errorf("dial: %w", context.DeadlineExceeded))
		in.WayrillTCP.ObserveTCP(session.WayrillDial, 2300*time.Microsecond, errors.New("refused"))
		in.WayrillTCP.ObserveTCP(session.WayrillDNS, 55*time.Millisecond, context.Canceled)
		row := map[string]int64{}
		sm.AppendWayrillTimings(map[string]map[string]int64{"sharing": row})
		if row["highTcpIdentifyMs1"] != 0 || row["highTcpDialMs1"] != 1 ||
			row["highTcpCancelledMs5000"] != 1 || row["highTcpCancelledMicros"] != 3000000 ||
			row["highTcpTimeoutMicros"] != 16000000 || row["highTcpFailedMicros"] != 2300 ||
			row["highTcpReplyMs5000"] != 1 || row["highTcpDnsErrors"] != 1 {
			t.Fatal("unexpected TCP observations", row)
		}
	})
}

func TestWayrillAdmissionAdaptsOnlyWithSustainedDemand(t *testing.T) {
	var gate admission
	now := time.Now()
	const normalHold = 50 * time.Millisecond
	gate.queues[background].PushBack(make(chan priorityLevel, 1))
	tick := func() time.Duration {
		now = now.Add(500 * time.Millisecond)
		return gate.hold(now, normalHold)
	}
	if tick() != normalHold {
		t.Fatal("changed cold admission rate")
	}
	for range 16 {
		for range 12 {
			gate.lookup(60*time.Millisecond, false)
		}
		tick()
	}
	if got := tick(); got != normalHold/2 {
		t.Fatal("healthy ramp escaped bounds", got)
	}
	for range 12 {
		for range 12 {
			gate.lookup(150*time.Millisecond, false)
		}
		tick()
	}
	if got := gate.hold(now, normalHold); got != normalHold*5/4 {
		t.Fatal("pressure did not back off within bounds", got)
	}
	now = now.Add(3 * time.Second)
	if tick() != normalHold {
		t.Fatal("carried stale pressure across idle period")
	}
	gate.load.delayed = 2
	if tick() <= normalHold {
		t.Fatal("interactive wait ignored")
	}
}

func TestWayrillMixedAliasQueuesKeepOrderAndBudget(t *testing.T) {
	p := &trafficPriority{}
	p.Rules.High.Ports = [][2]uint16{{53, 53}}
	p.Rules.Background.Ports = [][2]uint16{{5000, 5000}}
	flows := wayrillUDPFlows{metadata: &wayrillAttribution{priority: p}}
	q := flows.newPendingQueue()
	f := &bandwidthFlow{meta: flows.metadata, port: 5000, level: background}
	push := func(port net.Port, seq byte) {
		peer := net.UDPDestination(net.LocalHostIP, port)
		packet := buf.New()
		packet.UDP = &peer
		if err := packet.WriteByte(seq); err != nil {
			t.Fatal(err)
		}
		pushWayrillPacket(q, packet)
	}
	pop := func(port net.Port, seq byte) {
		b, ok := q.pop()
		if !ok {
			t.Fatal("closed")
		}
		defer b.Release()
		if b.UDP.Port != port || b.Byte(0) != seq {
			t.Fatal("unexpected order", b.UDP.Port, b.Bytes())
		}
	}
	for i := range 5 {
		push(5000, byte(i))
	}
	q.isolateAlias(f, 53)
	for i := range 7 {
		push(53, byte(i))
	}
	push(443, 0)
	pop(53, 0)
	pop(443, 0)
	pop(53, 1)
	pop(5000, 0)
	q.isolateAlias(f, 443)
	pop(53, 2)
	var backlog udpBacklog
	peer := net.UDPDestination(net.LocalHostIP, 53)
	bulk := net.UDPDestination(net.LocalHostIP, 5000)
	now := time.Now()
	sent := &buf.Buffer{UDP: &peer}
	backlog.afterTurn(q, sent, now)
	backlog.afterTurn(q, &buf.Buffer{UDP: &bulk}, now)
	pop(53, 3)
	backlog.reset(q, &peer) // lost ownership before a pacing turn
	push(53, 7)
	if n := backlog.afterTurn(q, sent, now.Add(time.Second)); n != 0 || q.lanes.aging[background].marked == 0 {
		t.Fatal("stale packet reset the wrong queue")
	}
	q.limit = q.queued()
	credit := flows.queuedBytes.Load()
	push(53, 8)
	if flows.queuedBytes.Load() != credit || q.queued() != q.limit ||
		len(q.lanes.packets[background]) != 3 || len(q.lanes.packets[high]) != 5 {
		t.Fatalf("priority admission at capacity: high=%d background=%d", len(q.lanes.packets[high]), len(q.lanes.packets[background]))
	}
	push(5000, 42)
	for level, first := range map[priorityLevel]byte{background: 1, high: 4} {
		for i, packet := range q.lanes.packets[level] {
			if packet.Byte(0) != first+byte(i) {
				t.Fatal("lane reordered on overflow")
			}
		}
	}
	q.moveWayrillPackets(nil)
	if flows.queuedBytes.Load() != 0 {
		t.Fatal("leaked credit on teardown")
	}
}
