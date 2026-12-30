package tun

import (
	"bufio"
	"context"
	"fmt"
	"sync"
	"sync/atomic"
	"time"
)

type wayrillUDPBatchKey struct{}

type wayrillQueryEntry struct {
	queued  time.Time
	address string
	secret  [32]byte
	query   wayrillQuery
	ctx     context.Context
	reply   chan wayrillResult
}

type wayrillResult struct {
	Index    *int             `json:"index"`
	Identity *wayrillIdentity `json:"identity,omitempty"`
	Pending  bool             `json:"pending,omitempty"`
	Reuse    bool             `json:"reuse,omitempty"`
}

// First observations and retries have independent, bounded IPC capacity.
type wayrillBatcher struct {
	ctx                   context.Context
	cancel                context.CancelFunc
	worker                sync.WaitGroup
	udp, dns, interactive lookupQueues
	tcp                   [3]lookupQueues
}

type lookupQueues struct {
	first, retries chan *wayrillQueryEntry
	pressure       *admissionStats
	spareRetries   *atomic.Int32
}

func newWayrillBatcher(m *wayrillAttribution) *wayrillBatcher {
	ctx, cancel := context.WithCancel(context.Background())
	b := &wayrillBatcher{ctx: ctx, cancel: cancel}
	if m != nil && m.endpoint == "" {
		return b
	}
	if m == nil || m.priority == nil {
		b.udp = b.start(4, 4, wayrillUDPPendingLimit, nil, time.Millisecond)
		return b
	}
	// Bulk UDP benefits from larger batches. Lend two first-pass workers
	// to TCP whose app priority is unknown until the observer replies.
	// Keep retries separate so slow lookups never occupy those workers.
	b.udp = b.start(2, 4, wayrillUDPPendingLimit, nil, time.Millisecond)
	// At most 24 of the observer's 32 slots, including a dedicated DNS lane.
	b.dns = b.start(1, 1, wayrillBatchLimit, nil, 0)
	if len(m.priority.Rules.High.Ports) != 0 {
		b.interactive = b.start(1, 1, wayrillBatchLimit, nil, 0)
	}
	tcp := func(first, retry int) lookupQueues {
		return b.start(first, retry, maxWaitingPerClass, &m.pressure.lookupQueue, 0)
	}
	b.tcp[background] = tcp(1, 1)
	b.tcp[normal] = tcp(4, 2)
	b.tcp[high] = tcp(3, 3)
	m.batches = b
	return b
}

func (b *wayrillBatcher) start(first, retries, limit int, pressure *admissionStats, delay time.Duration) lookupQueues {
	q := lookupQueues{make(chan *wayrillQueryEntry, limit), make(chan *wayrillQueryEntry, limit), pressure, new(atomic.Int32)}
	q.spareRetries.Store(int32(retries))
	for range first {
		b.worker.Go(func() { b.run(q.first, nil, pressure, 0) })
	}
	for range retries {
		b.worker.Go(func() { b.run(q.retries, q.spareRetries, pressure, delay) })
	}
	return q
}

func (b *wayrillBatcher) close() {
	b.cancel()
	b.worker.Wait()
}

func (b *wayrillBatcher) lookup(ctx context.Context, address string, secret [32]byte, query wayrillQuery, queues lookupQueues) (wayrillIdentity, error) {
	ctx, cancel := context.WithTimeout(ctx, 1800*time.Millisecond)
	defer cancel()
	queue := queues.first
	for attempt := 0; ; attempt++ {
		if err := b.ctx.Err(); err != nil {
			return wayrillIdentity{}, err
		}
		request := &wayrillQueryEntry{address: address, secret: secret, query: query, ctx: ctx, reply: make(chan wayrillResult, 1)}
		if p := queues.pressure; p != nil {
			request.queued = time.Now()
			count(p.waiting, 1)
			select {
			case queue <- request:
			default:
				count(p.waiting, -1)
				count(p.full, 1)
				return wayrillIdentity{}, fmt.Errorf("TUN observer queue full")
			}
		} else {
			select {
			case queue <- request:
			case <-ctx.Done():
				return wayrillIdentity{}, ctx.Err()
			case <-b.ctx.Done():
				return wayrillIdentity{}, b.ctx.Err()
			}
		}
		select {
		case result, ok := <-request.reply:
			if !ok {
				return wayrillIdentity{}, fmt.Errorf("no verified socket owner")
			}
			if result.Identity != nil {
				return *result.Identity, ctx.Err()
			}
			// Only an authenticated pending reply reaches here. If vanished
			// sockets are occupying all retry workers, allow one more fast
			// observation after the helper's process reconciliation interval.
			// Never retry a transport failure or extend the lookup deadline.
			if attempt == 0 && queues.spareRetries.Load() == 0 {
				select {
				case <-time.After(100 * time.Millisecond):
					continue
				case <-ctx.Done():
					return wayrillIdentity{}, ctx.Err()
				case <-b.ctx.Done():
					return wayrillIdentity{}, b.ctx.Err()
				}
			}
			queue = queues.retries
		case <-ctx.Done():
			return wayrillIdentity{}, ctx.Err()
		case <-b.ctx.Done():
			return wayrillIdentity{}, b.ctx.Err()
		}
	}
}

const wayrillBatchLimit = 512

func (b *wayrillBatcher) run(queue <-chan *wayrillQueryEntry, spareRetries *atomic.Int32, pressure *admissionStats, delay time.Duration) {
	var stream observerStream
	defer stream.close()
	idle := time.NewTimer(5 * time.Second)
	defer idle.Stop()
	queries := make([]*wayrillQueryEntry, 0, wayrillBatchLimit)
	for b.ctx.Err() == nil {
		select {
		case <-idle.C:
			stream.close()
			continue
		case first := <-queue:
			queries = append(queries, first)
		case <-b.ctx.Done():
			return
		}
		// Drain queued bursts without delaying the first observation of
		// short-lived sockets. Only bulk UDP retries wait for more work.
		if delay == 0 {
		drain:
			for len(queries) < cap(queries) {
				select {
				case next := <-queue:
					queries = append(queries, next)
				default:
					break drain
				}
			}
		} else {
			timer := time.NewTimer(delay)
		gather:
			for len(queries) < cap(queries) {
				select {
				case next := <-queue:
					queries = append(queries, next)
				case <-timer.C:
					break gather
				case <-b.ctx.Done():
					timer.Stop()
					return
				}
			}
			timer.Stop()
		}
		if pressure != nil {
			var micros int64
			for _, q := range queries {
				micros += time.Since(q.queued).Microseconds()
			}
			count(pressure.waiting, -int64(len(queries)))
			count(pressure.queued, int64(len(queries)))
			count(pressure.waitMicros, micros)
		}
		if spareRetries != nil {
			spareRetries.Add(-1)
		}
		b.exchange(&stream, queries, spareRetries == nil)
		if spareRetries != nil {
			spareRetries.Add(1)
		}
		if stream.conn != nil {
			// Retire before the helper's longer idle timeout.
			idle.Reset(5 * time.Second)
		}
		for _, q := range queries {
			close(q.reply)
		}
		clear(queries)
		queries = queries[:0]
	}
}

func (b *wayrillBatcher) exchange(stream *observerStream, queries []*wayrillQueryEntry, firstPass bool) {
	first := queries[0]
	request := struct {
		UDP       [][4]any `json:"udp,omitempty"`
		TCP       [][4]any `json:"tcp,omitempty"`
		FirstPass bool     `json:"firstPass,omitempty"`
		Reuse     bool     `json:"reuse"`
	}{FirstPass: firstPass, Reuse: true}
	tuples := &request.UDP
	if first.query.Network == "tcp" {
		tuples = &request.TCP
	}
	*tuples = make([][4]any, 0, len(queries))
	active := make([]*wayrillQueryEntry, 0, len(queries))
	for _, q := range queries {
		if q.ctx.Err() == nil && q.address == first.address && q.secret == first.secret && q.query.Network == first.query.Network {
			active = append(active, q)
			*tuples = append(*tuples, [4]any{q.query.Source, q.query.SourcePort, q.query.Destination, q.query.DestinationPort})
		}
	}
	if len(active) == 0 {
		return
	}
	// Close unanswered result channels on EOF or error. No failed query can
	// acquire an unmatched identity, and valid results progress immediately.
	var reuse bool
	_ = stream.exchange(b.ctx, first.address, first.secret, request, func(reader *bufio.Reader, auth wayrillResponseAuthenticator) error {
		for i := range active {
			var reply wayrillResult
			if err := readWayrillIdentity(reader, auth, &reply); err != nil {
				return err
			}
			if reply.Index == nil || *reply.Index < 0 || *reply.Index >= len(active) || active[*reply.Index] == nil {
				return fmt.Errorf("invalid TUN identity index")
			}
			if (reply.Identity != nil) == reply.Pending || (reply.Pending && !firstPass) {
				return fmt.Errorf("invalid TUN identity result")
			}
			if reply.Reuse && i != len(active)-1 {
				return fmt.Errorf("premature TUN reuse grant")
			}
			reuse = reply.Reuse
			active[*reply.Index].reply <- reply
			active[*reply.Index] = nil
		}
		return nil
	})
	if !reuse {
		stream.close()
	}
}
