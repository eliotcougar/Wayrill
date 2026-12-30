package tun

import (
	"container/list"
	"context"
	"encoding/binary"
	"math/bits"
	"sync"
	"sync/atomic"
	"time"

	"github.com/xtls/xray-core/common/net"
	"github.com/xtls/xray-core/common/protocol"
	"github.com/xtls/xray-core/common/protocol/bittorrent"
	"github.com/xtls/xray-core/common/session"
	"golang.org/x/net/dns/dnsmessage"
)

// BEP 29 gives each direction its own 16-bit ID. Normalize to the
// initiator's sending ID, keeping zero available for ordinary UDP. Only
// Xray's validated SYN may create a new peer route. A data-like header
// alone is not evidence of a peer.
type utpID uint32

func utpStream(b []byte, reply bool) (utpID, bool) {
	if len(b) < 20 || b[0]&15 != 1 || b[0] > 0x41 {
		return 0, false
	}
	if !reply && isDNSQuestion(b) {
		return 0, false
	}
	id := binary.BigEndian.Uint16(b[2:4])
	syn := b[0] == 0x41
	if syn {
		if reply {
			return 0, false
		}
		if _, err := bittorrent.SniffUTP(b); err != nil {
			return 0, false
		}
	}
	if syn || reply {
		id++
	}
	return 1<<16 | utpID(id), syn
}

// A DNS transaction ID of 0x4100 and a two-letter name can produce
// exactly the 20 bytes of a uTP SYN. Other IDs can mimic data on an
// existing stream. Check the question itself without reserving a port.
func isDNSQuestion(b []byte) bool {
	// One question and no answers. On uTP this is the timestamp field.
	if binary.BigEndian.Uint32(b[4:8]) != 1<<16 {
		return false
	}
	var p dnsmessage.Parser
	h, err := p.Start(b)
	if err != nil || h.Response || h.OpCode != 0 {
		return false
	}
	q, err := p.Question()
	return err == nil && q.Class == dnsmessage.ClassINET && q.Type != 0
}

type peerEndpoint struct {
	local, remote net.Address
	port          net.Port
}

func (key udpFlowKey) endpoint() peerEndpoint {
	return peerEndpoint{key.src.Address, key.dst.Address, key.dst.Port}
}

// TCP and UDP have different socket IDs. Correlate only the same process
// generation, on the same TUN, local address and remote IP:port.
type peerKey struct {
	peerEndpoint
	pid     uint32
	started int64
}

// Bounded per-inbound evidence, ordered by observation. Callers supply
// the lock. Reading a hint never extends its lifetime.
type peerHistory[K comparable, V any] struct {
	entries map[K]*list.Element
	order   list.List
}

type peerHint[K comparable, V any] struct {
	key   K
	value V
	until time.Time
}

func (h *peerHistory[K, V]) lookup(key K, now time.Time) (V, bool) {
	if e := h.entries[key]; e != nil {
		hint := e.Value.(*peerHint[K, V])
		if now.Before(hint.until) {
			return hint.value, true
		}
	}
	var zero V
	return zero, false
}

func (h *peerHistory[K, V]) forget(key K) {
	if e := h.entries[key]; e != nil {
		h.order.Remove(e)
		delete(h.entries, key)
	}
}

func (h *peerHistory[K, V]) remember(key K, value V, until time.Time) {
	if h.entries == nil {
		h.entries = make(map[K]*list.Element)
	}
	if e := h.entries[key]; e != nil {
		hint := e.Value.(*peerHint[K, V])
		if !until.Before(hint.until) {
			hint.value, hint.until = value, until
			h.order.MoveToBack(e)
		}
		return
	}
	if h.order.Len() >= peerLimit {
		e := h.order.Front()
		hint := e.Value.(*peerHint[K, V])
		delete(h.entries, hint.key)
		*hint = peerHint[K, V]{key, value, until}
		h.order.MoveToBack(e)
		h.entries[key] = e
		return
	}
	h.entries[key] = h.order.PushBack(&peerHint[K, V]{key, value, until})
}

type pendingObservations struct {
	count   int
	changed chan struct{}
}

type peerIndex struct {
	// Until this inbound sees its first signal, unrelated TCP openers
	// can skip context lookups and the shared lock entirely.
	seen     atomic.Bool
	mu       sync.Mutex
	verified peerHistory[peerKey, uint64]
	pending  map[peerEndpoint]pendingObservations
}

const (
	peerLimit      = 4096
	peerLifetime   = 10 * time.Second
	peerLookupWait = 40 * time.Millisecond
	mseKeySize     = 96
	mseMaxPadding  = 512
)

// Only unverified observations need a ticket. Their number is already bounded
// by the UDP admission limit. Start the lifetime when the datagram arrives.
type peerObservation struct {
	index    *peerIndex
	endpoint peerEndpoint
	until    time.Time
	epoch    uint64
}

func (peers *peerIndex) begin(key udpFlowKey, epoch uint64) *peerObservation {
	ep := key.endpoint()
	peers.mu.Lock()
	defer peers.mu.Unlock()
	if peers.pending == nil {
		peers.pending = make(map[peerEndpoint]pendingObservations)
		peers.seen.Store(true)
	}
	p := peers.pending[ep]
	p.count++
	peers.pending[ep] = p
	return &peerObservation{peers, ep, time.Now().Add(peerLifetime), epoch}
}

// Each ticket is completed once, on attribution, rejection or teardown.
func (q *peerObservation) complete(owner session.WayrillSocketOwner) {
	if q == nil {
		return
	}
	peers := q.index
	peers.mu.Lock()
	defer peers.mu.Unlock()
	peers.publishLocked(q.endpoint, owner, q.until, q.epoch)
	ep := q.endpoint
	p := peers.pending[ep]
	p.count--
	if p.count == 0 {
		if p.changed != nil {
			close(p.changed)
		}
		delete(peers.pending, ep)
	} else {
		peers.pending[ep] = p
	}
}

func (peers *peerIndex) observe(key udpFlowKey, owner session.WayrillSocketOwner, epoch uint64) {
	peers.mu.Lock()
	defer peers.mu.Unlock()
	peers.publishLocked(key.endpoint(), owner, time.Now().Add(peerLifetime), epoch)
}

func (peers *peerIndex) publishLocked(ep peerEndpoint, owner session.WayrillSocketOwner, until time.Time, epoch uint64) {
	if owner.PID == 0 || owner.Started <= 0 || epoch != session.WayrillUDPEpoch() || !time.Now().Before(until) {
		return
	}

	if p := peers.pending[ep]; p.changed != nil {
		close(p.changed)
		p.changed = nil
		peers.pending[ep] = p
	}
	if peers.verified.entries == nil {
		// A signal on an already attributed socket skips begin.
		peers.seen.Store(true)
	}
	peers.verified.remember(peerKey{ep, owner.PID, owner.Started}, epoch, until)
}

// Allocate a notification and timer only when TCP actually races a UDP
// lookup. A second client may be contacting this same endpoint concurrently.
func (peers *peerIndex) known(ctx context.Context, key peerKey) bool {
	var timeout <-chan time.Time
	for {
		peers.mu.Lock()
		if epoch, ok := peers.verified.lookup(key, time.Now()); ok && epoch == session.WayrillUDPEpoch() {
			peers.mu.Unlock()
			return true
		}
		ep := key.peerEndpoint
		p := peers.pending[ep]
		if p.count == 0 {
			peers.mu.Unlock()
			return false
		}
		if p.changed == nil {
			p.changed = make(chan struct{})
			peers.pending[ep] = p
		}
		peers.mu.Unlock()
		if timeout == nil {
			timeout = time.After(peerLookupWait)
		}
		select {
		case <-p.changed:
		case <-ctx.Done():
			return false
		case <-timeout:
			return false
		}
	}
}

// Request more data only for a plausible peer. The dispatcher still gives
// native protocol sniffers priority.
func (peers *peerIndex) SniffPeer(ctx context.Context, b []byte) (bool, error) {
	if !peers.seen.Load() {
		return false, nil
	}
	in := session.InboundFromContext(ctx)
	out := session.OutboundsFromContext(ctx)
	if len(out) == 0 || in == nil || in.WayrillSocketOwner.PID == 0 || in.WayrillSocketOwner.Started <= 0 {
		return false, nil
	}
	dst := out[len(out)-1].OriginalTarget
	if dst.Network != net.Network_TCP || len(b) > mseKeySize+mseMaxPadding || (len(b) >= 2 && b[0] == 22 && b[1] == 3) {
		return false, nil
	}
	key := peerKey{peerEndpoint{in.Source.Address, dst.Address, dst.Port}, in.WayrillSocketOwner.PID, in.WayrillSocketOwner.Started}
	if !peers.known(ctx, key) || !resemblesMSE(b) {
		return false, nil
	}
	if len(b) < mseKeySize {
		return false, protocol.ErrProtoNeedMoreData
	}
	return true, nil
}

// MSE begins with a 96-byte public value and up to 512 bytes of padding.
// Shape alone is insufficient. This fallback runs only after the regular
// sniffers, and requires independent same-process, same-endpoint evidence.
func resemblesMSE(b []byte) bool {
	b = b[:min(len(b), mseKeySize)]
	// For a partial read, assume each missing byte could be distinct
	// and high-bit set. If even that fails, don't stall the connection.
	missing := mseKeySize - len(b)
	const minDistinct, minHigh = 56, 16
	if missing >= minDistinct {
		return true
	}
	var seen [4]uint64
	high := 0
	for _, c := range b {
		high += int(c >> 7)
		seen[c>>6] |= uint64(1) << (c & 63)
	}
	n := 0
	for _, v := range seen {
		n += bits.OnesCount64(v)
	}
	return high+missing >= minHigh && n+missing >= minDistinct
}
