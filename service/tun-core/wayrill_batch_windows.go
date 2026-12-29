package tun

import (
	"bufio"
	"context"
	"fmt"
	"io"
	"sync"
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
}

// First observations and retries have independent, bounded IPC capacity.
type wayrillBatcher struct {
	ctx      context.Context
	cancel   context.CancelFunc
	worker   sync.WaitGroup
	udp, dns lookupQueues
	tcp      [3]lookupQueues
}

type lookupQueues struct {
	first, retries chan *wayrillQueryEntry
	pressure       *admissionStats
}

func newWayrillBatcher(m *wayrillAttribution) *wayrillBatcher {
	ctx, cancel := context.WithCancel(context.Background())
	b := &wayrillBatcher{ctx: ctx, cancel: cancel}
	b.udp = b.start(4, wayrillUDPPendingLimit, nil)
	if m != nil && m.priority != nil && m.endpoint != "" {
		// Separate lanes keep a peer burst from filling the observer ahead of
		// interactive requests. Together with UDP we use at most 22 of 32 slots.
		// DNS must still verify ownership, without queuing behind bulk UDP.
		b.dns = b.start(1, wayrillBatchLimit, nil)
		for level := range b.tcp {
			b.tcp[level] = b.start(1+level, maxWaitingPerClass, &m.pressure.lookupQueue)
		}
		m.batches = b
	}
	return b
}

func (b *wayrillBatcher) start(workers, limit int, pressure *admissionStats) lookupQueues {
	q := lookupQueues{make(chan *wayrillQueryEntry, limit), make(chan *wayrillQueryEntry, limit), pressure}
	for range workers {
		b.worker.Go(func() { b.run(q.first, true, pressure) })
		b.worker.Go(func() { b.run(q.retries, false, pressure) })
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
	for _, queue := range []chan *wayrillQueryEntry{queues.first, queues.retries} {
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
		case <-ctx.Done():
			return wayrillIdentity{}, ctx.Err()
		case <-b.ctx.Done():
			return wayrillIdentity{}, b.ctx.Err()
		}
	}
	return wayrillIdentity{}, fmt.Errorf("no verified socket owner")
}

const wayrillBatchLimit = 512

func (b *wayrillBatcher) run(queue <-chan *wayrillQueryEntry, firstPass bool, pressure *admissionStats) {
	queries := make([]*wayrillQueryEntry, 0, wayrillBatchLimit)
	for b.ctx.Err() == nil {
		select {
		case first := <-queue:
			queries = append(queries, first)
		case <-b.ctx.Done():
			return
		}
		if pressure != nil {
			// Drain the existing TCP burst without adding a timer to a lone request.
		drain:
			for len(queries) < cap(queries) {
				select {
				case next := <-queue:
					queries = append(queries, next)
				default:
					break drain
				}
			}
			var micros int64
			for _, q := range queries {
				micros += time.Since(q.queued).Microseconds()
			}
			count(pressure.waiting, -int64(len(queries)))
			count(pressure.queued, int64(len(queries)))
			count(pressure.waitMicros, micros)
		} else {
			timer := time.NewTimer(time.Millisecond)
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
		b.exchange(queries, firstPass)
		for _, q := range queries {
			close(q.reply)
		}
		clear(queries)
		queries = queries[:0]
	}
}

func (b *wayrillBatcher) exchange(queries []*wayrillQueryEntry, firstPass bool) {
	first := queries[0]
	request := struct {
		UDP       [][4]any `json:"udp,omitempty"`
		TCP       [][4]any `json:"tcp,omitempty"`
		FirstPass bool     `json:"firstPass,omitempty"`
	}{FirstPass: firstPass}
	tuples := &request.UDP
	if first.query.Network == "tcp" {
		tuples = &request.TCP
	}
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
	_ = wayrillAttributionExchange(b.ctx, first.address, first.secret, request, func(reader *bufio.Reader, auth wayrillResponseAuthenticator) error {
		for range active {
			var reply wayrillResult
			if err := readWayrillIdentity(reader, auth, &reply); err != nil {
				if err == io.EOF {
					return nil
				}
				return err
			}
			if reply.Index == nil || *reply.Index < 0 || *reply.Index >= len(active) || active[*reply.Index] == nil {
				return fmt.Errorf("invalid TUN identity index")
			}
			if (reply.Identity != nil) == reply.Pending || (reply.Pending && !firstPass) {
				return fmt.Errorf("invalid TUN identity result")
			}
			active[*reply.Index].reply <- reply
			active[*reply.Index] = nil
		}
		return nil
	})
}
