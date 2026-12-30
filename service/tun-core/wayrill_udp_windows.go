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
	utp utpID
}

// Even a valid route cannot share a socket across process generations, NAT
// origins, or different process masks from the attribution companion.
type udpConeKey struct {
	wire, origin net.Destination
	inbound      string
	user         string
	owner        session.WayrillSocketOwner
	rule         string
	outbound     string
	family       net.AddressFamily
}

type wayrillUDPFlow struct {
	download    buf.WayrillMeter
	backlog     udpBacklog
	bandwidth   *bandwidthFlow
	key         udpFlowKey
	cone        udpConeKey
	aliases     map[*list.Element]struct{}
	cancel      context.CancelFunc
	pending     bool
	retiring    bool
	binding     wayrillUDPBinding
	observation *peerObservation
	created     time.Time
	replies     *wayrillUDPReplyStats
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

// A retired association can identify a stream, never authorize a route.
type udpSender struct {
	origin net.Destination
	owner  session.WayrillSocketOwner
}

type wayrillUDPBinding struct {
	origin  net.Destination
	owner   session.WayrillSocketOwner
	user    string
	until   time.Time
	failed  bool
	refresh *wayrillUDPRefresh
}

type wayrillUDPRefresh struct {
	observation *peerObservation
	queue       *packetQueue
	firstHeld   time.Time
	cancel      context.CancelFunc
	done        chan struct{}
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

// One lookup resolves either a primary destination or a FullCone alias.
// The active set tracks socket lifetimes separately from destinations, so
// closing a connection cannot retire its replacement at the same address.
type udpRoute struct {
	primary *udpConn
	alias   *list.Element
}

type wayrillUDPFlows struct {
	mu             sync.RWMutex
	active         map[*udpConn]struct{}
	routes         map[udpFlowKey]udpRoute
	aliasOrder     list.List
	retiredUTP     peerHistory[udpFlowKey, udpSender]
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
		active:      make(map[*udpConn]struct{}),
		routes:      make(map[udpFlowKey]udpRoute),
		cones:       make(map[udpConeKey]*udpConn),
		epoch:       session.WayrillUDPEpoch(),
		attribution: newWayrillBatcher(metadata),
		retiring:    make(chan struct{}, 4),
	}
}

func (u *wayrillUDPFlows) attachLocked(c *udpConn) {
	u.active[c] = struct{}{}
	u.routes[c.wayrill.key] = udpRoute{primary: c}
}

func (u *wayrillUDPFlows) detachLocked(c *udpConn) {
	delete(u.active, c)
	delete(u.routes, c.wayrill.key)
}

// A cache hit never extends the verified route's lifetime or mutates the FIFO.
func (u *wayrillUDPFlows) lookupLocked(key udpFlowKey, now time.Time) (*udpConn, *wayrillUDPBinding) {
	route := u.routes[key]
	if c := route.primary; c != nil {
		return c, &c.wayrill.binding
	}
	if entry := route.alias; entry != nil {
		alias := entry.Value.(*wayrillUDPAlias)
		if now.Before(alias.expires) {
			return alias.conn, &alias.binding
		}
	}
	return nil, nil
}

// Resolve a possible uTP continuation against the live association before
// falling back to ordinary traffic on the same pair of UDP endpoints.
func (u *wayrillUDPFlows) packetBindingLocked(key udpFlowKey, syn bool, now time.Time) (udpFlowKey, *udpConn, *wayrillUDPBinding) {
	c, b := u.lookupLocked(key, now)
	if key.utp != 0 && !syn && c == nil {
		if _, known := u.retiredUTP.lookup(key, now); known {
			return key, nil, nil
		}
		key.utp = 0
		c, b = u.lookupLocked(key, now)
	}
	return key, c, b
}

// Active uTP aliases cannot be reconstructed from a later data packet.
// Renew their idle deadline periodically without touching the FIFO for
// ordinary UDP or extending the proof of socket ownership.
func (u *wayrillUDPFlows) activePeerAlias(key udpFlowKey, c *udpConn, now time.Time) *list.Element {
	if key.utp != 0 && key != c.wayrill.key {
		e := u.routes[key].alias
		if e != nil && e.Value.(*wayrillUDPAlias).expires.Sub(now) < wayrillUDPAliasTTL/2 {
			return e
		}
	}
	return nil
}

func (u *wayrillUDPFlows) packet(h *udpConnectionHandler, src, dst net.Destination, b *buf.Buffer) {
	candidate := udpFlowKey{src: src, dst: dst}
	var syn, signal bool
	if u.metadata.peers != nil {
		candidate.utp, syn = utpStream(b.Bytes(), false)
		// A client can retry a failed uTP connection over encrypted TCP.
		signal = u.metadata.endpoint != "" && (syn || isPeerQuery(b.Bytes()))
	}
	arrived := time.Now()
	if !signal {
		u.mu.RLock()
		now := time.Now()
		key, c, binding := u.packetBindingLocked(candidate, syn, now)
		if c != nil && u.epoch == session.WayrillUDPEpoch() && u.activePeerAlias(key, c, now) == nil &&
			(binding.until.IsZero() || binding.until.Sub(now) > wayrillUDPVerifyAhead ||
				(binding.refresh != nil && now.Before(binding.until))) {
			pushWayrillPacket(c.queue, b)
			u.mu.RUnlock()
			return
		}
		u.mu.RUnlock()
	}

	u.mu.Lock()
	defer u.mu.Unlock()
	if u.closed {
		b.Release()
		return
	}
	if epoch := session.WayrillUDPEpoch(); epoch != u.epoch {
		u.clearLocked()
		u.epoch = epoch
	}
	now := time.Now()
	key, c, binding := u.packetBindingLocked(candidate, syn, now)
	if c != nil {
		u.enqueueLocked(c, key, binding, b, signal, arrived, now)
		return
	}
	if !u.hasCapacity(key, false) {
		count(u.metadata.pressure.udpLimit, 1)
		b.Release()
		return
	}
	if e := u.routes[key].alias; e != nil {
		u.removeAliasLocked(e)
	}
	queue := u.newPendingQueue()
	if pushWayrillPacket(queue, b) {
		var observation *peerObservation
		if signal {
			observation = u.metadata.peers.begin(key, u.epoch)
		}
		var expected udpSender
		if key.utp != 0 {
			if syn {
				u.retiredUTP.forget(key)
			} else {
				expected, _ = u.retiredUTP.lookup(key, now)
			}
		}
		u.startLocked(h, key, queue, expected, observation, arrived)
	}
}

func (u *wayrillUDPFlows) enqueueLocked(c *udpConn, key udpFlowKey, binding *wayrillUDPBinding, b *buf.Buffer, signal bool, arrived, now time.Time) {
	if e := u.activePeerAlias(key, c, now); e != nil {
		e.Value.(*wayrillUDPAlias).expires = now.Add(wayrillUDPAliasTTL)
		u.aliasOrder.MoveToBack(e)
	}
	if !binding.valid(now) {
		refresh := u.refreshLocked(c, key, binding)
		if refresh == nil {
			count(u.metadata.pressure.udpLimit, 1)
			b.Release()
		} else if pushWayrillPacket(refresh.queue, b) {
			if refresh.firstHeld.IsZero() {
				refresh.firstHeld = arrived
			}
			if signal && refresh.observation == nil {
				refresh.observation = u.metadata.peers.begin(key, u.epoch)
			}
		}
		return
	}
	if !binding.until.IsZero() && binding.until.Sub(now) <= wayrillUDPVerifyAhead {
		u.refreshLocked(c, key, binding)
	}
	if pushWayrillPacket(c.queue, b) && signal {
		f := c.wayrill
		switch {
		case binding.origin.Address == nil:
			if f.observation == nil {
				f.observation = u.metadata.peers.begin(key, u.epoch)
			}
		case f.pending && now.Sub(f.created) >= wayrillUDPOwnerTTL:
			// Do not extend the initial ownership proof during a long admission wait.
			return
		case binding.owner.PID != 0:
			u.metadata.peers.observe(key, binding.owner, u.epoch)
		}
	}
}

func pushWayrillPacket(queue *packetQueue, b *buf.Buffer) bool {
	if queue.push(b) {
		return true
	}
	b.Release()
	return false
}

func (u *wayrillUDPFlows) newPendingQueue() *packetQueue {
	// Let short bursts survive the first ownership lookup under the same
	// per-flow and aggregate limits as an established connection.
	queue := newPacketQueue(udpQueueLimit)
	queue.budget = &u.queuedBytes
	queue.metadata = u.metadata
	return queue
}

func (u *wayrillUDPFlows) startLocked(h *udpConnectionHandler, key udpFlowKey, queue *packetQueue, expected udpSender, observation *peerObservation, arrived time.Time) {
	c := &udpConn{handler: h, src: key.src, dst: key.dst, queue: queue,
		wayrill: &wayrillUDPFlow{key: key, pending: true, created: arrived}}
	c.wayrill.observation = observation
	c.wayrill.binding = wayrillUDPBinding{owner: expected.owner, origin: expected.origin}
	u.attachLocked(c)
	u.pending++
	count(u.metadata.pressure.udpPending, 1)
	go h.handleConnection(c, key.dst)
}

func (u *wayrillUDPFlows) refreshLocked(c *udpConn, key udpFlowKey, binding *wayrillUDPBinding) *wayrillUDPRefresh {
	if refresh := binding.refresh; refresh != nil {
		return refresh
	}
	if !u.hasCapacity(key, true) {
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
		refresh.discard()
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
		refresh.discard()
		return
	}
	if binding.user != user || binding.origin != in.Source || binding.owner != in.WayrillSocketOwner {
		// Never transfer the old association's queue or its replies. Only
		// datagrams held after expiry can start a new, independently routed
		// flow, and only if the replacement socket already existed then.
		u.retireBindingLocked(c, key, binding)
		// A replacement socket cannot inherit a previous uTP handshake.
		if key.utp == 0 && binding.owner.PID != 0 && in.Source == key.src && !refresh.firstHeld.Before(binding.until) && refresh.canRedispatch(in.WayrillSocketOwner) {
			u.startLocked(c.handler, key, refresh.queue, udpSender{owner: in.WayrillSocketOwner}, refresh.observation, refresh.firstHeld)
		} else {
			refresh.discard()
		}
		return
	}
	binding.failed = false
	binding.until = observed.Add(wayrillUDPOwnerTTL)
	refresh.observation.complete(binding.owner)
	refresh.queue.moveWayrillPackets(c.queue)
}

func (r *wayrillUDPRefresh) discard() {
	r.observation.complete(session.WayrillSocketOwner{})
	r.queue.moveWayrillPackets(nil)
}

func (r *wayrillUDPRefresh) canRedispatch(owner session.WayrillSocketOwner) bool {
	if r.firstHeld.IsZero() || time.Since(r.firstHeld) >= wayrillUDPOwnerTTL ||
		owner.PID == 0 || owner.Started <= 0 || owner.Endpoint == 0 {
		return false
	}
	// Windows reports liCreateTimestamp in UTC FILETIME ticks. A socket
	// opened during the lookup cannot have sent the held datagram.
	held := udpFiletime(r.firstHeld)
	return uint64(owner.Started) <= held && owner.Endpoint <= held
}

func udpFiletime(at time.Time) uint64 {
	ft := windows.NsecToFiletime(at.UnixNano())
	return uint64(ft.HighDateTime)<<32 | uint64(ft.LowDateTime)
}

func (u *wayrillUDPFlows) retireBindingLocked(c *udpConn, key udpFlowKey, binding *wayrillUDPBinding) {
	if binding.user == "wr-nat" && key != c.wayrill.key {
		// NAT origin evidence is specific to this translated destination.
		u.removeAliasLocked(u.routes[key].alias)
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
	_, ok := u.active[c]
	return ok && u.epoch == session.WayrillUDPEpoch()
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

func (b *udpBacklog) afterTurn(q *packetQueue, sent *buf.Buffer, now time.Time) int {
	q.mu.Lock()
	defer q.mu.Unlock()
	b, items := b.lane(q, sent.UDP)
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
	dropped := agedPrefix(sent, *items, b.marked)
	for i, packet := range (*items)[:dropped] {
		(*items)[i] = nil
		q.releaseBudget(packet)
		packet.Release()
	}
	*items = (*items)[dropped:]
	b.marked = len(*items)
	b.deadline = now.Add(100 * time.Millisecond)
	return dropped
}

// DHT and multiple uTP streams can share a single UDP endpoint. Only
// scan an overdue burst, stopping at a new handshake or stream boundary.
func agedPrefix(sent *buf.Buffer, items []*buf.Buffer, marked int) int {
	if marked == 0 {
		return 0
	}
	stream, _ := utpStream(sent.Bytes(), false)
	run := 0
	for _, packet := range items[:min(len(items), marked+2)] {
		if packet.UDP == nil || *packet.UDP != *sent.UDP {
			break
		}
		if id, syn := utpStream(packet.Bytes(), false); syn || id != stream {
			break
		}
		run++
	}
	return max(0, run-2)
}

func (u *wayrillUDPFlows) checkPacket(c *udpConn, b *buf.Buffer) (active, permitted bool) {
	u.mu.RLock()
	active = u.activeLocked(c)
	if !active || c.wayrill.pending || b.UDP == nil {
		u.mu.RUnlock()
		return active, false
	}
	candidate := udpFlowKey{src: c.src, dst: *b.UDP}
	var syn bool
	if u.metadata.peers != nil {
		candidate.utp, syn = utpStream(b.Bytes(), false)
	}
	now := time.Now()
	// The queued primary already identifies its active socket. An alias
	// or a different uTP stream must still resolve to that same socket.
	key, owner, binding := candidate, c, &c.wayrill.binding
	if candidate != c.wayrill.key {
		key, owner, binding = u.packetBindingLocked(candidate, syn, now)
	}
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
			if n := c.wayrill.backlog.afterTurn(c.queue, packet, time.Now()); n > 0 {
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
		key, binding := u.replyBindingLocked(c, peer, p, now)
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

func (u *wayrillUDPFlows) replyBindingLocked(c *udpConn, peer net.Destination, p []byte, now time.Time) (udpFlowKey, *wayrillUDPBinding) {
	key := udpFlowKey{src: c.src, dst: peer}
	if u.metadata.peers != nil {
		if id, _ := utpStream(p, true); id != 0 {
			key.utp = id
			if found, binding := u.lookupLocked(key, now); found == c {
				return key, binding
			}
			key.utp = 0
		}
	}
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

type socketOwnerState uint8

const (
	socketOwnerVerified socketOwnerState = iota
	socketOwnerExpired
	socketOwnerVerifying
)

func (b *wayrillUDPBinding) ownerState(now time.Time) socketOwnerState {
	// An inbound without native ownership requirements never needs a refresh.
	if b.until.IsZero() || now.Before(b.until) {
		return socketOwnerVerified
	}
	if b.refresh != nil {
		return socketOwnerVerifying
	}
	return socketOwnerExpired
}

func (b *wayrillUDPBinding) valid(now time.Time) bool {
	return b.ownerState(now) == socketOwnerVerified
}

func (u *wayrillUDPFlows) tryReply(c *udpConn, p []byte, peer net.Destination) (bool, error) {
	u.mu.RLock()
	defer u.mu.RUnlock()
	if !u.activeLocked(c) {
		return false, context.Canceled
	}
	now := time.Now()
	_, binding := u.replyBindingLocked(c, peer, p, now)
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
		c.wayrill.download.Record(len(p))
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

// Publish a verified peer signal before waiting for QoS admission or
// routing. A TCP opener can arrive while the datagram is still queued.
func (u *wayrillUDPFlows) attributed(c *udpConn, in *session.Inbound) bool {
	// A short-lived sender may close before its first observation. Do not
	// credit the next bind on that port with the queued packets, even when
	// peer detection is disabled or both sockets belong to the same PID.
	if bound := in.WayrillSocketOwner.Endpoint; bound != 0 && bound > udpFiletime(c.wayrill.created) {
		c.queue.mu.Lock()
		dropped := c.queue.queued()
		c.queue.mu.Unlock()
		count(u.metadata.pressure.udpStale, int64(dropped))
		return false
	}
	if u.metadata.peers == nil {
		return true
	}
	u.mu.Lock()
	defer u.mu.Unlock()
	f := c.wayrill
	if !u.activeLocked(c) {
		return false
	}
	if !f.binding.accepts(in) {
		u.retiredUTP.forget(f.key)
		return false
	}
	f.binding.origin, f.binding.owner = in.Source, in.WayrillSocketOwner
	f.observation.complete(in.WayrillSocketOwner)
	f.observation = nil
	return true
}

func (b *wayrillUDPBinding) accepts(in *session.Inbound) bool {
	if b.origin.Address != nil {
		return b.origin == in.Source && b.owner == in.WayrillSocketOwner
	}
	return b.owner.PID == 0 || b.owner == in.WayrillSocketOwner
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
	// Recheck the expected sender at the final dispatch, including
	// loopback and flows with traffic inspection disabled.
	if in == nil || in.User == nil || !f.binding.accepts(in) {
		return false
	}
	u.pending--
	count(u.metadata.pressure.udpPending, -1)
	f.pending = false
	if in.User.Email != "" && in.User.Email != "wr-ics6" {
		f.binding = wayrillUDPBinding{origin: in.Source, owner: in.WayrillSocketOwner,
			user: in.User.Email, until: f.created.Add(wayrillUDPOwnerTTL)}
		if f.binding.owner.PID != 0 && len(u.active) >= udpCleanupThreshold && !u.checkingClosed {
			u.checkingClosed = true
			u.attribution.worker.Go(u.checkClosedSockets)
		}
	}
	out := session.OutboundsFromContext(ctx)
	ob := out[len(out)-1]
	if !shareable || ob.Target != ob.OriginalTarget || !ob.Target.Address.Family().IsIP() {
		return true
	}
	if !f.binding.identified() {
		// An unresolved/ambiguous local owner must never join a known session.
		return true
	}
	key := udpConeKey{c.src, in.Source, in.Tag, in.User.Email, in.WayrillSocketOwner, rule, ob.Tag, ob.Target.Address.Family()}
	if active := u.cones[key]; active != nil {
		active.queue.isolateAlias(active.wayrill.bandwidth, uint16(c.dst.Port))
		c.queue.moveWayrillPackets(active.queue)
		u.detachLocked(c)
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
		if u.aliasOrder.Len() < wayrillUDPAliasLimit && now.Before(oldest.Value.(*wayrillUDPAlias).expires) {
			break
		}
		u.removeAliasLocked(oldest)
	}
	entry := u.aliasOrder.PushBack(&wayrillUDPAlias{key, conn, now.Add(wayrillUDPAliasTTL), binding})
	u.routes[key] = udpRoute{alias: entry}
	if conn.wayrill.aliases == nil {
		conn.wayrill.aliases = make(map[*list.Element]struct{})
	}
	conn.wayrill.aliases[entry] = struct{}{}
}

// Shared traffic is identified by its origin. Local flows that requested
// application attribution require a verified socket owner.
func (b *wayrillUDPBinding) identified() bool {
	return b.owner.PID != 0 || b.user == "" || b.user == "wr-nat" || b.user == "wr-ics6"
}

// Rules can reload and outbound sockets can close mid-transfer. Remember
// only the recently observed connection ID and sender for redispatch.
func (u *wayrillUDPFlows) retirePeer(key udpFlowKey, b *wayrillUDPBinding) {
	if key.utp == 0 || u.closed || b.origin.Address == nil || !b.identified() {
		return
	}
	u.retiredUTP.remember(key, udpSender{b.origin, b.owner}, time.Now().Add(peerLifetime))
}

func (u *wayrillUDPFlows) removeAliasLocked(entry *list.Element) {
	alias := entry.Value.(*wayrillUDPAlias)
	if alias.key.utp != 0 && time.Now().Before(alias.expires) {
		u.retirePeer(alias.key, &alias.binding)
	}
	if refresh := u.stopVerificationLocked(&alias.binding); refresh != nil {
		refresh.discard()
	}
	delete(u.routes, alias.key)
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
	if _, ok := u.active[c]; !ok {
		return
	}
	u.detachLocked(c)
	if !f.pending {
		u.retirePeer(f.key, &f.binding)
	}
	f.observation.complete(session.WayrillSocketOwner{})
	if refresh := u.stopVerificationLocked(&f.binding); refresh != nil {
		refresh.discard()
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
	for c := range u.active {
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
		ready := q.readyLocked()
		q.mu.Unlock()
		if timer == nil {
			timer = time.NewTimer(timeout)
		}
		select {
		case <-ready:
		case <-timer.C:
			timeout = 0
		}
	}
}

func (q *packetQueue) releaseBudget(b *buf.Buffer) {
	if q.budget != nil {
		size := queuedUDPBytes(b)
		q.budget.Add(-size)
		if q.metadata != nil {
			count(q.metadata.pressure.udpBytes, -size)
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
	q.closeLocked()
	q.mu.Unlock()
	for _, packets := range batches {
		for i, packet := range packets {
			packets[i] = nil
			q.releaseBudget(packet)
			if to == nil || !to.push(packet) {
				packet.Release()
			}
		}
	}
}
