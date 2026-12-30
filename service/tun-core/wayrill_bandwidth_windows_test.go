//go:build windows

package tun

import (
	"bytes"
	"context"
	"io"
	"sync/atomic"
	"testing"
	"testing/synctest"
	"time"

	"github.com/xtls/xray-core/app/stats"
	"github.com/xtls/xray-core/common/buf"
	"github.com/xtls/xray-core/common/net"
)

func TestWayrillPacerSharedDebtAndCancellation(t *testing.T) {
	synctest.Test(t, func(t *testing.T) {
		p := new(trafficPriority)
		p.pacing[down].rate = 125000
		m := &wayrillAttribution{priority: p}
		ctx, cancel := context.WithCancel(t.Context())
		local := bandwidthFlow{meta: m, ctx: ctx, level: background}
		shared := bandwidthFlow{meta: &wayrillAttribution{priority: p}, ctx: t.Context(), source: 1, level: high}
		start := time.Now()
		if err := local.send(down, 12500, 0); err != nil {
			t.Fatal(err)
		}
		done := make(chan error, 1)
		go func() { err := local.send(down, 12500, 0); done <- err }()
		synctest.Wait()
		if p.pacing[down].queue.pending != 1 {
			t.Fatal("missed queued download")
		}
		if err := shared.send(up, 1000, 0); err != nil || time.Since(start) > 0 {
			t.Fatal("download blocked upload")
		}
		cancel()
		if err := <-done; err != context.Canceled {
			t.Fatal(err)
		}
		if err := shared.send(down, 1000, 0); err != nil {
			t.Fatal(err)
		}
		if elapsed := time.Since(start); elapsed < 95*time.Millisecond || elapsed > 100*time.Millisecond || p.pacing[down].queue.pending != 0 {
			t.Fatalf("expected one host turn, got %v", elapsed)
		}
	})
}

func TestWayrillPacedTCPPreservesDataAndFullConePorts(t *testing.T) {
	synctest.Test(t, func(t *testing.T) {
		p := new(trafficPriority)
		p.pacing[down].rate = 1000000
		p.Rules.High.Ports = [][2]uint16{{53, 53}}
		m := &wayrillAttribution{priority: p}
		highBytes := new(stats.Counter)
		m.pressure.band[high].bytes[up] = highBytes
		flow := &bandwidthFlow{meta: m, ctx: t.Context(), port: 443, level: normal}
		if err := flow.send(up, 71, 53); err != nil || highBytes.Value() != 71 {
			t.Fatal("alias lost its priority")
		}
		out := new(buf.MultiBufferContainer)
		defer out.Close()
		writer := TCPWriter{Writer: out, flow: flow}
		input := bytes.Repeat([]byte("ordered payload"), 10000)
		start := time.Now()
		if err := writer.WriteMultiBuffer(buf.MultiBuffer{buf.FromBytes(input)}); err != nil {
			t.Fatal(err)
		}
		got := make([]byte, len(input))
		if n, err := out.Read(got); err != nil || n != len(input) || !bytes.Equal(got, input) {
			t.Fatal("bad TCP split")
		}
		if d := time.Since(start); d < 140*time.Millisecond || d > 151*time.Millisecond {
			t.Fatalf("unexpected pacing %s", d)
		}
	})
}

func TestWayrillStandingQueueShortensTCPBurstsOnlyWhileCongested(t *testing.T) {
	p := new(trafficPriority)
	p.pacing[up].rate = 4000000
	f := &bandwidthFlow{meta: &wayrillAttribution{priority: p}, level: normal}
	control := &p.pacing[up].queue.classes[normal].sources[0].delay
	now := time.Now()
	for i := 0; i <= 6; i++ {
		when := now.Add(time.Duration(i) * 20 * time.Millisecond)
		control.observe(when, 40*time.Millisecond)
		if (f.quantum(up) < 16000) != (i >= 5) {
			t.Fatal("failed to distinguish burst from standing queue")
		}
	}
	control.observe(now.Add(time.Second), time.Millisecond)
	if f.quantum(up) != 16000 {
		t.Fatal("did not recover")
	}
}

func TestWayrillSmallLimitBoundsInteractiveWait(t *testing.T) {
	synctest.Test(t, func(t *testing.T) {
		p := new(trafficPriority)
		p.pacing[down].rate = 12500 // 0.1 Mbit/s
		m := &wayrillAttribution{priority: p}
		f := &bandwidthFlow{meta: m, ctx: t.Context(), level: background}
		interactive := &bandwidthFlow{meta: m, ctx: t.Context(), level: high, source: 1}
		out := new(buf.MultiBufferContainer)
		defer out.Close()
		payload := bytes.Repeat([]byte("flow"), 4096)
		w := TCPWriter{Writer: out, flow: f}
		done := make(chan error, 1)
		go func() { done <- w.WriteMultiBuffer(buf.MultiBuffer{buf.FromBytes(payload)}) }()
		synctest.Wait()
		start := time.Now()
		if err := interactive.send(down, 100, 0); err != nil {
			t.Fatal(err)
		}
		if d := time.Since(start); d > 30*time.Millisecond {
			t.Fatalf("one background buffer blocked ICS for %v", d)
		}
		if err := <-done; err != nil {
			t.Fatal(err)
		}
		got := make([]byte, len(payload))
		if n, err := out.Read(got); err != nil || n != len(payload) || !bytes.Equal(got, payload) || time.Since(start) < time.Second {
			t.Fatal("lost data or ignored cap")
		}
	})
}

func TestWayrillCongestedUDPPreservesFreshPacketsAndSparseAliases(t *testing.T) {
	var backlog udpBacklog
	m := new(wayrillAttribution)
	flows := &wayrillUDPFlows{metadata: m}
	q := flows.newPendingQueue()
	peer := net.UDPDestination(net.LocalHostIP, 443)
	other := net.UDPDestination(net.LocalHostIP, 53)
	sent := &buf.Buffer{UDP: &peer}
	push := func(destination net.Destination) {
		b := buf.New()
		b.UDP = &destination
		q.push(b)
	}
	pop := func() { b, _ := q.pop(); b.Release() }
	now := time.Now()
	for range 7 {
		push(peer)
	}
	if backlog.afterTurn(q, sent, now) != 0 {
		t.Fatal("discarded first burst")
	}
	pop()
	for range 4 {
		push(peer)
	}
	if n := backlog.afterTurn(q, sent, now.Add(120*time.Millisecond)); n != 6 || len(q.items) != 4 {
		t.Fatalf("discarded %d; wanted only six aged packets", n)
	}
	pop()
	push(other)
	for range 3 {
		push(peer)
	}
	if n := backlog.afterTurn(q, sent, now.Add(240*time.Millisecond)); n != 1 || len(q.items) != 6 {
		t.Fatal("trimmed across another destination")
	}
	q.moveWayrillPackets(nil)
	if flows.queuedBytes.Load() != 0 {
		t.Fatal("leaked UDP queue budget")
	}
}

func TestWayrillCongestedUDPRespectsPeerStreams(t *testing.T) {
	peer := net.UDPDestination(net.LocalHostIP, 6881)
	data := append([]byte{1, 0, 0, 10}, make([]byte, 16)...)
	other := bytes.Clone(data)
	other[3]++
	for _, control := range [][]byte{[]byte(testPeerQuery), other} {
		flows := wayrillUDPFlows{metadata: new(wayrillAttribution)}
		q := flows.newPendingQueue()
		push := func(p []byte) {
			packet := buf.FromBytes(bytes.Clone(p))
			packet.UDP = &peer
			q.push(packet)
		}
		for range 5 {
			push(data)
		}
		push(control)
		for range 3 {
			push(data)
		}
		var backlog udpBacklog
		now := time.Now()
		backlog.afterTurn(q, &buf.Buffer{UDP: &peer}, now)
		sent, _ := q.pop()
		drops := backlog.afterTurn(q, sent, now.Add(time.Second))
		sent.Release()
		if drops != 2 || len(q.items) != 6 || !bytes.Equal(q.items[2].Bytes(), control) {
			t.Fatalf("trimmed across a peer stream boundary: %d drops", drops)
		}
		q.moveWayrillPackets(nil)
		if flows.queuedBytes.Load() != 0 {
			t.Fatal("leaked queue budget after trimming")
		}
	}
}

type failSecondChunk struct{ delivered int64 }

func (w *failSecondChunk) WriteMultiBuffer(mb buf.MultiBuffer) error {
	defer buf.ReleaseMulti(mb)
	if w.delivered != 0 {
		return io.ErrClosedPipe
	}
	w.delivered = int64(mb.Len())
	return nil
}

func TestWayrillPartialPacedDownload(t *testing.T) {
	synctest.Test(t, func(t *testing.T) {
		p := new(trafficPriority)
		p.pacing[down].rate = 125000
		m := &wayrillAttribution{priority: p}
		priority, adapter := new(stats.Counter), new(stats.Counter)
		m.pressure.band[normal].bytes[down] = priority
		var link atomic.Uint64
		sink := new(failSecondChunk)
		w := TCPWriter{Writer: sink, flow: &bandwidthFlow{meta: m, ctx: t.Context(), level: normal}, Counter: adapter}
		w.SetWayrillDownload(&link)
		if err := w.WriteMultiBuffer(buf.MultiBuffer{buf.FromBytes(make([]byte, 16000))}); err != io.ErrClosedPipe {
			t.Fatal("lost write failure", err)
		}
		if sink.delivered <= 0 || adapter.Value() != sink.delivered || priority.Value() != sink.delivered || link.Load() != uint64(sink.delivered) {
			t.Fatalf("delivered %d, adapter %d, priority %d, link %d", sink.delivered, adapter.Value(), priority.Value(), link.Load())
		}
	})
}
