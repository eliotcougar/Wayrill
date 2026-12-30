package tun

import (
	"container/list"
	"encoding/binary"
	"net/netip"
	"sync"
	"time"
)

// The unprivileged router can answer captured endpoints only. TCP replies
// must also match the peer. UDP deliberately allows another source (FullCone).
// This is a bound on packet injection, not another routing or ownership cache.
type replyKey struct {
	local, peer         [16]byte
	localPort, peerPort uint16
	protocol            byte
	ipv6                bool
}
type replyEntry struct {
	key  replyKey
	last time.Time
}
type fragmentKey struct {
	src, dst netip.Addr
	id       uint32
	protocol byte
}
type nextFragment struct {
	offset int
	until  time.Time
}

const replyLimit = 1 << 16

type replyScope struct {
	mu     sync.Mutex
	recent map[replyKey]*list.Element
	order  list.List
	// Only the return pump accesses fragments.
	fragments map[fragmentKey]nextFragment
}

func endpoint(p packet, reply bool) (replyKey, bool) {
	if len(p.payload) < 8 || p.src.IsLoopback() || p.dst.IsLoopback() || p.src.Is4In6() || p.dst.Is4In6() || p.src.IsMulticast() || p.src.IsUnspecified() {
		return replyKey{}, false
	}
	local, peer := p.src, p.dst
	a, b := binary.BigEndian.Uint16(p.payload), binary.BigEndian.Uint16(p.payload[2:])
	if reply {
		local, peer = peer, local
		a, b = b, a
	}
	// No zone or interface pointers in the bounded reply table. Keep
	// the family explicit even though mapped IPv6 addresses are rejected.
	key := replyKey{protocol: p.proto, ipv6: local.Is6()}
	switch p.proto {
	case protoTCP:
		if len(p.payload) < tcpHeaderSize {
			return key, false
		}
		key.peer, key.peerPort = peer.As16(), b
	case protoUDP:
	case protoICMPv4, protoICMPv6:
		// Only echo exchanges, including errors quoting the original echo.
		v4 := p.proto == protoICMPv4
		if v4 != local.Is4() {
			return key, false
		}
		kind := p.payload[0]
		if reply && ((v4 && (kind == 3 || kind == 11)) || (!v4 && (kind == 1 || kind == 2 || kind == 3))) {
			quote := p.payload[8:]
			size := ipv6HeaderSize
			if v4 {
				size = ipv4HeaderSize
			}
			if len(quote) < size+8 {
				return key, false
			}
			if v4 {
				if quote[0] != 0x45 || quote[9] != protoICMPv4 || netip.AddrFrom4([4]byte(quote[12:16])) != local {
					return key, false
				}
			} else if quote[0]>>4 != 6 || quote[6] != protoICMPv6 || netip.AddrFrom16([16]byte(quote[8:24])) != local {
				return key, false
			}
			p.payload = quote[size:]
			reply = false
		}
		if (v4 && kindOfEcho(reply, 8, 0) != p.payload[0]) || (!v4 && kindOfEcho(reply, 128, 129) != p.payload[0]) {
			return key, false
		}
		a = binary.BigEndian.Uint16(p.payload[4:])
	default:
		return key, false
	}
	key.local, key.localPort = local.As16(), a
	return key, true
}
func kindOfEcho(reply bool, request, response byte) byte {
	if reply {
		return response
	}
	return request
}

func (r *replyScope) observe(raw []byte) {
	p, ok := parsePacket(raw, 0)
	if !ok || p.offset != 0 {
		return
	}
	key, ok := endpoint(p, false)
	if !ok {
		return
	}
	r.mu.Lock()
	defer r.mu.Unlock()
	if r.recent == nil {
		r.recent = make(map[replyKey]*list.Element)
	}
	if e := r.recent[key]; e != nil {
		r.order.MoveToFront(e)
		e.Value.(*replyEntry).last = time.Now()
		return
	}
	// Only the entry storage survives eviction. The old permission must not.
	if r.order.Len() >= replyLimit {
		e := r.order.Back()
		entry := e.Value.(*replyEntry)
		delete(r.recent, entry.key)
		*entry = replyEntry{key, time.Now()}
		r.order.MoveToFront(e)
		r.recent[key] = e
		return
	}
	r.recent[key] = r.order.PushFront(&replyEntry{key, time.Now()})
}

func (r *replyScope) accept(raw []byte) bool {
	p, ok := parsePacket(raw, 0)
	if !ok {
		return false
	}
	// The stack writes canonical IP headers only. No routing extensions,
	// hidden trailing data, or overlapping/out-of-order fragments.
	size := ipv4HeaderSize
	if p.src.Is6() {
		size = ipv6HeaderSize
		if p.fragment {
			size += fragmentHeaderSize
		}
	}
	if len(raw) != size+len(p.payload) || len(p.payload) == 0 || (p.more && len(p.payload)%8 != 0) {
		return false
	}
	now := time.Now()
	f := fragmentKey{p.src, p.dst, p.id, p.proto}
	if p.offset != 0 {
		next := r.fragments[f]
		if p.offset != next.offset || !now.Before(next.until) {
			return false
		}
		delete(r.fragments, f)
	} else {
		key, ok := endpoint(p, true)
		if !ok {
			return false
		}
		r.mu.Lock()
		e := r.recent[key]
		allowed := e != nil && now.Sub(e.Value.(*replyEntry).last) < 10*time.Minute
		r.mu.Unlock()
		if !allowed {
			return false
		}
	}
	if p.more {
		if r.fragments == nil || len(r.fragments) >= 1024 {
			r.fragments = make(map[fragmentKey]nextFragment)
		}
		r.fragments[f] = nextFragment{p.offset + len(p.payload), now.Add(5 * time.Second)}
	}
	return true
}
