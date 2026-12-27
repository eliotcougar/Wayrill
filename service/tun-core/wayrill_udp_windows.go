package tun

import (
	"container/list"
	"context"
	"errors"
	"io"
	"sync"
	"sync/atomic"
	"time"

	"github.com/xtls/xray-core/common/buf"
	"github.com/xtls/xray-core/common/net"
	"github.com/xtls/xray-core/common/session"
	"github.com/xtls/xray-core/features/stats"
	"golang.org/x/sys/windows"
)

type udpFlowKey struct {
	src net.Destination
	dst net.Destination
}

// Even a valid route cannot share a socket across process generations, NAT
// origins, or different process masks from the attribution companion.
type udpConeKey struct {
	wire, origin net.Destination
	inbound      string
	user         string
	owner        session.WayrillUDPOwner
	rule         string
	outbound     string
	family       net.AddressFamily
}

type wayrillUDPFlow struct {
	backlog   udpBacklog
	bandwidth *bandwidthFlow
	key       udpFlowKey
	cone      udpConeKey
	aliases   map[*list.Element]struct{}
	cancel    context.CancelFunc
	pending   bool
	retiring  bool
	binding   wayrillUDPBinding
	created   time.Time
	replies   *wayrillUDPReplyStats
}

type wayrillUDPReplyStats struct {
	downlink, ownership, ringFull stats.Counter
}

type wayrillUDPAlias struct {
	key     udpFlowKey
	conn    *udpConn
	expires time.Time
	binding wayrillUDPBinding
}

type wayrillUDPBinding struct {
	origin  net.Destination
	owner   session.WayrillUDPOwner
	user    string
	until   time.Time
	failed  bool
	refresh *wayrillUDPRefresh
}

type wayrillUDPRefresh struct {
	queue     *packetQueue
	firstHeld time.Time
	cancel    context.CancelFunc
	done      chan struct{}
}

const (
	wayrillUDPFlowLimit  = 16384
	wayrillUDPAliasLimit = 16384
	wayrillUDPAliasTTL   = time.Minute
	// Native UDP ownership is sampled. A continuously active flow must not
	// keep an old process identity alive indefinitely after an endpoint rebind.
	wayrillUDPOwnerTTL     = 2 * time.Second
	wayrillUDPVerifyAhead  = 250 * time.Millisecond
	wayrillUDPPendingLimit = 4096
)

type wayrillUDPFlows struct {
	mu             sync.RWMutex
	flows          map[udpFlowKey]*udpConn
	aliases        map[udpFlowKey]*list.Element
	aliasOrder     list.List
	cones          map[udpConeKey]*udpConn
	epoch          uint64
	pending        int
	checkingClosed bool
	retiring       chan struct{}
	queuedBytes    atomic.Int64
	closed         bool
	attribution    *wayrillBatcher
	metadata       *wayrillAttribution
}

func newWayrillUDPFlows(metadata *wayrillAttribution) *wayrillUDPFlows {
	return &wayrillUDPFlows{
		metadata:    metadata,
		flows:       make(map[udpFlowKey]*udpConn),
		aliases:     make(map[udpFlowKey]*list.Element),
		cones:       make(map[udpConeKey]*udpConn),
		epoch:       session.WayrillUDPEpoch(),
		attribution: newWayrillBatcher(metadata),
		retiring:    make(chan struct{}, 4),
	}
}

// A cache hit never extends the verified route's lifetime or mutates the FIFO.
func (u *wayrillUDPFlows) lookupLocked(key udpFlowKey, now time.Time) (*udpConn, *wayrillUDPBinding) {
	if c := u.flows[key]; c != nil {
		return c, &c.wayrill.binding
	}
	if entry := u.aliases[key]; entry != nil {
		alias := entry.Value.(*wayrillUDPAlias)
		if now.Before(alias.expires) {
			return alias.conn, &alias.binding
		}
	}
	return nil, nil
}

func (u *wayrillUDPFlows) packet(h *udpConnectionHandler, src, dst net.Destination, b *buf.Buffer) {
	key := udpFlowKey{src, dst}
	u.mu.RLock()
	now := time.Now()
	if c, binding := u.lookupLocked(key, now); c != nil && u.epoch == session.WayrillUDPEpoch() &&
		(binding.until.IsZero() || binding.until.Sub(now) > wayrillUDPVerifyAhead ||
			(binding.refresh != nil && now.Before(binding.until))) {
		pushWayrillPacket(c.queue, b)
		u.mu.RUnlock()
		return
	}
	u.mu.RUnlock()

	arrived := now
	u.mu.Lock()
	defer u.mu.Unlock()
	if !u.closed {
		now := time.Now()
		if epoch := session.WayrillUDPEpoch(); epoch != u.epoch {
			u.clearLocked()
			u.epoch = epoch
		}
		if c, binding := u.lookupLocked(key, now); c != nil {
			remaining := binding.until.Sub(now)
			if binding.until.IsZero() || remaining > 0 {
				if !binding.until.IsZero() && remaining <= wayrillUDPVerifyAhead {
					u.refreshLocked(c, key, binding)
				}
				pushWayrillPacket(c.queue, b)
			} else if refresh := u.refreshLocked(c, key, binding); refresh != nil {
				if !refresh.queue.push(b) {
					b.Release()
				} else if refresh.firstHeld.IsZero() {
					refresh.firstHeld = arrived
				}
			} else {
				count(u.metadata.pressure.udpLimit, 1)
				b.Release()
			}
			return
		}
		if len(u.flows) < wayrillUDPFlowLimit && u.pending < wayrillUDPPendingLimit {
			if entry := u.aliases[key]; entry != nil {
				u.removeAliasLocked(entry)
			}
			queue := u.newPendingQueue()
			if !queue.push(b) {
				b.Release()
				return
			}
			u.startLocked(h, key, queue, session.WayrillUDPOwner{})
			return
		}
		count(u.metadata.pressure.udpLimit, 1)
	}
	b.Release()
}

func pushWayrillPacket(queue *packetQueue, b *buf.Buffer) {
	if !queue.push(b) {
		b.Release()
	}
}

func (u *wayrillUDPFlows) newPendingQueue() *packetQueue {
	// Let short bursts survive the first ownership lookup under the same
	// per-flow and aggregate limits as an established connection.
	queue := newPacketQueue(udpQueueLimit)
	queue.budget = &u.queuedBytes
	queue.pressure = &u.metadata.pressure
	return queue
}

func (u *wayrillUDPFlows) startLocked(h *udpConnectionHandler, key udpFlowKey, queue *packetQueue, expected session.WayrillUDPOwner) {
	c := &udpConn{handler: h, src: key.src, dst: key.dst, queue: queue,
		wayrill: &wayrillUDPFlow{key: key, pending: true, created: time.Now()}}
	c.wayrill.binding.owner = expected
	u.flows[key] = c
	u.pending++
	count(u.metadata.pressure.udpPending, 1)
	go h.handleConnection(c, key.dst)
}

func (u *wayrillUDPFlows) refreshLocked(c *udpConn, key udpFlowKey, binding *wayrillUDPBinding) *wayrillUDPRefresh {
	if refresh := binding.refresh; refresh != nil {
		return refresh
	}
	if u.pending >= wayrillUDPPendingLimit {
		return nil
	}
	ctx := context.WithValue(u.attribution.ctx, wayrillUDPBatchKey{}, u.attribution)
	ctx, cancel := context.WithCancel(ctx)
	refresh := &wayrillUDPRefresh{queue: u.newPendingQueue(), cancel: cancel, done: make(chan struct{})}
	binding.refresh = refresh
	u.pending++
	count(u.metadata.pressure.udpPending, 1)
	go u.verify(ctx, c, key, binding, refresh)
	return refresh
}

func (u *wayrillUDPFlows) verify(ctx context.Context, c *udpConn, key udpFlowKey, binding *wayrillUDPBinding, refresh *wayrillUDPRefresh) {
	in := session.Inbound{Source: key.src}
	observed := time.Now()
	user, err := u.metadata.identity(ctx, key.src, key.dst, &in)
	u.mu.Lock()
	defer u.mu.Unlock()
	if binding.refresh != refresh {
		return
	}
	u.stopVerificationLocked(binding)
	if !u.activeLocked(c) {
		refresh.queue.moveWayrillPackets(nil)
		return
	}
	if err != nil {
		// Suspend forwarding until a fresh observation succeeds. A transient
		// IPC failure is not evidence that the underlying socket changed.
		binding.failed = true
		stopAt := binding.until.Add(wayrillUDPOwnerTTL)
		if observed.After(stopAt) {
			u.retireBindingLocked(c, key, binding)
		} else if observed.Before(binding.until) {
			binding.until = observed
		}
		refresh.queue.moveWayrillPackets(nil)
		return
	}
	if binding.user != user || binding.origin != in.Source || binding.owner != in.WayrillUDPOwner {
		// Never transfer the old association's queue or its replies. Only
		// datagrams held after expiry can start a new, independently routed
		// flow, and only if the replacement socket already existed then.
		u.retireBindingLocked(c, key, binding)
		if binding.owner.PID != 0 && in.Source == key.src && !refresh.firstHeld.Before(binding.until) && refresh.canRedispatch(in.WayrillUDPOwner) {
			u.startLocked(c.handler, key, refresh.queue, in.WayrillUDPOwner)
		} else {
			refresh.queue.moveWayrillPackets(nil)
		}
		return
	}
	binding.failed = false
	binding.until = observed.Add(wayrillUDPOwnerTTL)
	refresh.queue.moveWayrillPackets(c.queue)
}

func (r *wayrillUDPRefresh) canRedispatch(owner session.WayrillUDPOwner) bool {
	if r.firstHeld.IsZero() || time.Since(r.firstHeld) >= wayrillUDPOwnerTTL ||
		owner.PID == 0 || owner.Started <= 0 || owner.Endpoint == 0 {
		return false
	}
	// Windows reports liCreateTimestamp in UTC FILETIME ticks. A socket
	// opened during the lookup cannot have sent the held datagram.
	ft := windows.NsecToFiletime(r.firstHeld.UnixNano())
	held := uint64(ft.HighDateTime)<<32 | uint64(ft.LowDateTime)
	return uint64(owner.Started) <= held && owner.Endpoint <= held
}

func (u *wayrillUDPFlows) retireBindingLocked(c *udpConn, key udpFlowKey, binding *wayrillUDPBinding) {
	if binding.user == "wr-nat" && key != c.wayrill.key {
		// NAT origin evidence is specific to this translated destination.
		u.removeAliasLocked(u.aliases[key])
		return
	}
	u.removeLocked(c)
}

func (u *wayrillUDPFlows) stopVerificationLocked(binding *wayrillUDPBinding) *wayrillUDPRefresh {
	refresh := binding.refresh
	if refresh == nil {
		return nil
	}
	binding.refresh = nil
	refresh.cancel()
	close(refresh.done)
	u.pending--
	count(u.metadata.pressure.udpPending, -1)
	return refresh
}

func (u *wayrillUDPFlows) activeLocked(c *udpConn) bool {
	return u.flows[c.wayrill.key] == c && u.epoch == session.WayrillUDPEpoch()
}

// Each shaped flow has one queue consumer. Remember how much of the FIFO
// was already waiting a delay interval ago. This needs no per-packet clock
// or extra allocation on the fast path. Never trim across a FullCone alias
// or consume the last two datagrams of a burst.
type udpBacklog struct {
	deadline time.Time
	marked   int
}

// Select the same FIFO and age marker while holding q.mu, even if the
// socket acquired its first mixed-priority alias while we were pacing.
func (b *udpBacklog) lane(q *packetQueue, peer *net.Destination) (*udpBacklog, *[]*buf.Buffer) {
	if lanes := q.lanes; lanes != nil && peer != nil {
		level := lanes.flow.class(uint16(peer.Port))
		return &lanes.aging[level], &lanes.packets[level]
	}
	return b, &q.items
}

func (b *udpBacklog) reset(q *packetQueue, peer *net.Destination) {
	q.mu.Lock()
	defer q.mu.Unlock()
	lane, _ := b.lane(q, peer)
	lane.marked = 0
}

func (b *udpBacklog) afterTurn(q *packetQueue, peer net.Destination, now time.Time) int {
	q.mu.Lock()
	defer q.mu.Unlock()
	b, items := b.lane(q, &peer)
	if len(*items) < 3 {
		b.marked = 0
		return 0
	}
	if b.marked > 0 {
		b.marked-- // the current turn removed one packet from the marked prefix
		if b.marked > 0 && now.Before(b.deadline) {
			return 0
		}
	}
	dropped := 0
	for dropped < b.marked && len(*items) > 2 {
		head := (*items)[:3]
		if !samePeer(head[0], peer) || !samePeer(head[1], peer) || !samePeer(head[2], peer) {
			break
		}
		packet := head[0]
		head[0] = nil
		*items = (*items)[1:]
		q.releaseBudget(packet)
		packet.Release()
		dropped++
	}
	b.marked = len(*items)
	b.deadline = now.Add(100 * time.Millisecond)
	return dropped
}

func samePeer(packet *buf.Buffer, peer net.Destination) bool {
	return packet.UDP != nil && *packet.UDP == peer
}

func (u *wayrillUDPFlows) checkPacket(c *udpConn, b *buf.Buffer) (active, permitted bool) {
	u.mu.RLock()
	active = u.activeLocked(c)
	if !active || c.wayrill.pending || b.UDP == nil {
		u.mu.RUnlock()
		return active, false
	}
	key := udpFlowKey{c.src, *b.UDP}
	now := time.Now()
	owner, binding := u.lookupLocked(key, now)
	permitted = owner == c && binding.valid(now)
	renew := owner == c && !permitted && binding.owner.PID != 0 && binding.owner.Endpoint != 0 && !binding.failed
	u.mu.RUnlock()
	if !renew {
		return true, permitted
	}
	// Admission or shaping can outlast the proof even for a single
	// datagram. Join a fresh lookup for this exact local socket. A failed
	// lookup must not trigger a separate retry for each queued packet.
	u.mu.Lock()
	var refresh *wayrillUDPRefresh
	if u.activeLocked(c) {
		now = time.Now()
		if owner, current := u.lookupLocked(key, now); owner == c && current == binding && !binding.valid(now) && !binding.failed {
			refresh = u.refreshLocked(c, key, binding)
		}
	}
	u.mu.Unlock()
	if refresh != nil {
		<-refresh.done
	}
	u.mu.RLock()
	defer u.mu.RUnlock()
	now = time.Now()
	owner, current := u.lookupLocked(key, now)
	active = u.activeLocked(c)
	return active, active && owner == c && current == binding && binding.valid(now)
}

func (c *udpConn) readPacket() (*buf.Buffer, bool) {
	if c.wayrill == nil {
		return c.queue.pop()
	}
	flows := c.handler.wayrill
	flow := c.wayrill.bandwidth
	for {
		packet, ok := c.queue.pop()
		if !ok {
			return nil, false
		}
		active, permitted := flows.checkPacket(c, packet)
		if permitted && flow != nil && flow.meta.priority.pacing[up].rate > 0 {
			port := uint16(packet.UDP.Port)
			if err := flow.pace(up, int(packet.Len()), port); err != nil {
				packet.Release()
				return nil, false
			}
			if n := c.wayrill.backlog.afterTurn(c.queue, *packet.UDP, time.Now()); n > 0 {
				count(flow.meta.pressure.band[flow.class(port)].drops, int64(n))
			}
			// A grant is never an ownership proof. Revalidate after
			// waiting without holding the queue or flow table lock.
			active, permitted = flows.checkPacket(c, packet)
		}
		if permitted {
			flow.record(up, int(packet.Len()), uint16(packet.UDP.Port))
			return packet, true
		}
		c.wayrill.backlog.reset(c.queue, packet.UDP)
		packet.Release()
		count(flows.metadata.pressure.udpStale, 1)
		if !active {
			return nil, false
		}
	}
}

func (u *wayrillUDPFlows) reply(c *udpConn, p []byte, peer net.Destination) error {
	if err := c.wayrill.bandwidth.pace(down, len(p), uint16(peer.Port)); err != nil {
		return err
	}
	if done, err := u.tryReply(c, p, peer); done || err != nil {
		return err
	}
	u.mu.Lock()
	var refresh *wayrillUDPRefresh
	if u.activeLocked(c) {
		now := time.Now()
		key, binding := u.replyBindingLocked(c, peer, now)
		if binding != nil && !binding.valid(now) {
			refresh = u.refreshLocked(c, key, binding)
		}
	}
	u.mu.Unlock()
	if refresh != nil {
		// A single downlink reader owns p. Wait outside both table locks and
		// verify again because the lookup may have retired the whole flow.
		<-refresh.done
	}
	done, err := u.tryReply(c, p, peer)
	if !done && err == nil {
		c.wayrill.replies.dropOwnership()
	}
	return err
}

func (s *wayrillUDPReplyStats) dropOwnership() {
	if s != nil && s.ownership != nil {
		s.ownership.Add(1)
	}
}

func (u *wayrillUDPFlows) replyBindingLocked(c *udpConn, peer net.Destination, now time.Time) (udpFlowKey, *wayrillUDPBinding) {
	key := udpFlowKey{c.src, peer}
	if key == c.wayrill.key {
		return key, &c.wayrill.binding
	}
	if found, binding := u.lookupLocked(key, now); found == c {
		return key, binding
	}
	if c.wayrill.binding.user == "wr-nat" {
		// Proof for one translated destination does not authorize a reply from
		// another. An evicted NAT alias must be matched again on the uplink.
		return key, nil
	}
	return c.wayrill.key, &c.wayrill.binding
}

type udpOwnerState uint8

const (
	udpOwnerVerified udpOwnerState = iota
	udpOwnerExpired
	udpOwnerVerifying
)

func (b *wayrillUDPBinding) ownerState(now time.Time) udpOwnerState {
	// An inbound without native ownership requirements never needs a refresh.
	if b.until.IsZero() || now.Before(b.until) {
		return udpOwnerVerified
	}
	if b.refresh != nil {
		return udpOwnerVerifying
	}
	return udpOwnerExpired
}

func (b *wayrillUDPBinding) valid(now time.Time) bool {
	return b.ownerState(now) == udpOwnerVerified
}

func (u *wayrillUDPFlows) tryReply(c *udpConn, p []byte, peer net.Destination) (bool, error) {
	u.mu.RLock()
	defer u.mu.RUnlock()
	if !u.activeLocked(c) {
		return false, context.Canceled
	}
	now := time.Now()
	_, binding := u.replyBindingLocked(c, peer, now)
	if binding == nil {
		c.wayrill.replies.dropOwnership()
		return true, nil
	}
	if !binding.valid(now) {
		return false, nil
	}
	return true, session.WithWayrillUDPReply(u.epoch, func() error {
		err := c.handler.writePacket(p, peer, c.src)
		counters := c.wayrill.replies
		if err != nil {
			if errors.Is(err, windows.ERROR_BUFFER_OVERFLOW) {
				if counters != nil && counters.ringFull != nil {
					counters.ringFull.Add(1)
				}
				return nil
			}
			return err
		}
		if counters != nil && counters.downlink != nil {
			counters.downlink.Add(int64(len(p)))
		}
		c.wayrill.bandwidth.record(down, len(p), uint16(peer.Port))
		return nil
	})
}

func (u *wayrillUDPFlows) track(c *udpConn, cancel context.CancelFunc) bool {
	u.mu.Lock()
	defer u.mu.Unlock()
	if !u.activeLocked(c) {
		return false
	}
	c.wayrill.cancel = cancel
	return true
}

// settle runs after Xray's real dispatch decision, with its sniffing and
// Wayrill's attribution already applied. Only an outbound that preserves
// per-packet endpoints can share, and rewritten targets need their own reply mapping.
func (u *wayrillUDPFlows) settle(c *udpConn, ctx context.Context, rule string, shareable bool) bool {
	u.mu.Lock()
	defer u.mu.Unlock()
	f := c.wayrill
	if !u.activeLocked(c) || ctx.Err() != nil {
		return false
	}
	in := session.InboundFromContext(ctx)
	// A fresh dispatch takes a second ownership snapshot. Never carry a
	// held datagram across another intervening bind or process generation.
	if expected := f.binding.owner; expected.PID != 0 && (in == nil || in.WayrillUDPOwner != expected) {
		return false
	}
	u.pending--
	count(u.metadata.pressure.udpPending, -1)
	f.pending = false
	if in != nil && in.User != nil && in.User.Email != "" && in.User.Email != "wr-ics6" {
		f.binding = wayrillUDPBinding{origin: in.Source, owner: in.WayrillUDPOwner,
			user: in.User.Email, until: f.created.Add(wayrillUDPOwnerTTL)}
		if f.binding.owner.PID != 0 && len(u.flows) >= udpCleanupThreshold && !u.checkingClosed {
			u.checkingClosed = true
			u.attribution.worker.Go(u.checkClosedSockets)
		}
	}
	out := session.OutboundsFromContext(ctx)
	ob := out[len(out)-1]
	if !shareable || ob.Target != ob.OriginalTarget || !ob.Target.Address.Family().IsIP() {
		return true
	}
	if in.WayrillUDPOwner.PID == 0 && in.User.Email != "wr-nat" && in.User.Email != "wr-ics6" && in.User.Email != "" {
		// An unresolved/ambiguous local owner must never join a known session.
		return true
	}
	key := udpConeKey{c.src, in.Source, in.Tag, in.User.Email, in.WayrillUDPOwner, rule, ob.Tag, ob.Target.Address.Family()}
	if active := u.cones[key]; active != nil {
		active.queue.isolateAlias(active.wayrill.bandwidth, uint16(c.dst.Port))
		c.queue.moveWayrillPackets(active.queue)
		delete(u.flows, f.key)
		u.addAliasLocked(f.key, active, f.binding)
		return false
	}
	f.cone = key
	u.cones[key] = c
	return true
}

func (u *wayrillUDPFlows) addAliasLocked(key udpFlowKey, conn *udpConn, binding wayrillUDPBinding) {
	now := time.Now()
	for u.aliasOrder.Len() > 0 {
		oldest := u.aliasOrder.Front()
		if len(u.aliases) < wayrillUDPAliasLimit && now.Before(oldest.Value.(*wayrillUDPAlias).expires) {
			break
		}
		u.removeAliasLocked(oldest)
	}
	entry := u.aliasOrder.PushBack(&wayrillUDPAlias{key, conn, now.Add(wayrillUDPAliasTTL), binding})
	u.aliases[key] = entry
	if conn.wayrill.aliases == nil {
		conn.wayrill.aliases = make(map[*list.Element]struct{})
	}
	conn.wayrill.aliases[entry] = struct{}{}
}

func (u *wayrillUDPFlows) removeAliasLocked(entry *list.Element) {
	alias := entry.Value.(*wayrillUDPAlias)
	if refresh := u.stopVerificationLocked(&alias.binding); refresh != nil {
		refresh.queue.moveWayrillPackets(nil)
	}
	delete(u.aliases, alias.key)
	delete(alias.conn.wayrill.aliases, entry)
	u.aliasOrder.Remove(entry)
}

func (u *wayrillUDPFlows) finish(c *udpConn) {
	u.mu.Lock()
	defer u.mu.Unlock()
	if c.wayrill.retiring {
		c.wayrill.retiring = false
		<-u.retiring
	}
	u.removeLocked(c)
}

func (u *wayrillUDPFlows) removeLocked(c *udpConn) {
	f := c.wayrill
	if u.flows[f.key] != c {
		return
	}
	delete(u.flows, f.key)
	if refresh := u.stopVerificationLocked(&f.binding); refresh != nil {
		refresh.queue.moveWayrillPackets(nil)
	}
	for entry := range f.aliases {
		u.removeAliasLocked(entry)
	}
	if u.cones[f.cone] == c {
		delete(u.cones, f.cone)
	}
	if f.pending {
		u.pending--
		count(u.metadata.pressure.udpPending, -1)
	}
	if f.cancel != nil {
		f.cancel()
	}
	c.queue.moveWayrillPackets(nil)
}

func (u *wayrillUDPFlows) clearLocked() {
	for _, c := range u.flows {
		u.removeLocked(c)
	}
}

func (u *wayrillUDPFlows) close() {
	u.mu.Lock()
	u.closed = true
	u.clearLocked()
	u.mu.Unlock()
	u.attribution.close()
}

// Sniff without popping. This avoids moving bytes held by a reader or counting
// them twice when the normal dispatcher joins an existing outbound queue.
func (q *packetQueue) peekWayrillPackets(dst []byte, count int, timeout time.Duration) (int, error) {
	var timer *time.Timer
	defer func() {
		if timer != nil {
			timer.Stop()
		}
	}()
	for {
		q.mu.Lock()
		if q.closed {
			q.mu.Unlock()
			return 0, io.EOF
		}
		if timeout <= 0 || len(q.items) >= count {
			n := 0
			for _, packet := range q.items[:min(count, len(q.items))] {
				n += copy(dst[n:], packet.Bytes())
				if n == len(dst) {
					break
				}
			}
			q.mu.Unlock()
			return n, nil
		}
		q.mu.Unlock()
		if timer == nil {
			timer = time.NewTimer(timeout)
		}
		select {
		case <-q.notify:
		case <-timer.C:
			timeout = 0
		}
	}
}

func (q *packetQueue) releaseBudget(b *buf.Buffer) {
	if q.budget != nil {
		size := queuedUDPBytes(b)
		q.budget.Add(-size)
		if q.pressure != nil {
			count(q.pressure.udpBytes, -size)
		}
	}
}

// No pending flow has a consumer yet. Moving its queue is atomic with changing
// the destination index, so subsequent datagrams cannot pass buffered ones.
func (q *packetQueue) moveWayrillPackets(to *packetQueue) {
	q.mu.Lock()
	batches := [3][]*buf.Buffer{q.items}
	if q.lanes != nil {
		// Only a settled socket can have lanes. It is drained on teardown.
		batches = q.lanes.packets
		q.lanes = nil
	}
	q.items = nil
	if !q.closed {
		q.closed = true
		close(q.notify)
	}
	q.mu.Unlock()
	for _, packets := range batches {
		for _, packet := range packets {
			q.releaseBudget(packet)
			if to == nil || !to.push(packet) {
				packet.Release()
			}
		}
	}
}
