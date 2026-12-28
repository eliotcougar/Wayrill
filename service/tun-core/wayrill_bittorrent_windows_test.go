package tun

import (
	"bytes"
	"context"
	"sync/atomic"
	"testing"
	"testing/synctest"
	"time"

	"github.com/xtls/xray-core/app/dispatcher"
	"github.com/xtls/xray-core/app/router"
	"github.com/xtls/xray-core/common/buf"
	"github.com/xtls/xray-core/common/net"
	"github.com/xtls/xray-core/common/protocol"
	"github.com/xtls/xray-core/common/session"
	"github.com/xtls/xray-core/core"
)

const testPeerQuery = "d1:ad2:id20:abcdefghij01234567899:info_hash20:mnopqrstuvwxyz123456e1:q9:get_peers1:t2:aa1:y1:qe"

func TestWayrillDHTSharesEndpointsWithUTP(t *testing.T) {
	t.Run("separate routes", func(t *testing.T) { testPeerRoutes(t, true) })
	t.Run("shared route", func(t *testing.T) { testPeerRoutes(t, false) })
}

func testPeerRoutes(t *testing.T, split bool) {
	// Even an overlapping SYN while a DHT query is still pending
	// must reach the real protocol sniffer.
	ctx := context.WithValue(context.Background(), core.XrayKey(1), new(core.Instance))
	var next atomic.Uint64
	deliveries := make(chan udpTestDelivery, 8)
	om := udpTestOutbounds{handlers: make(map[string]*udpTestOutbound)}
	for _, tag := range []string{"direct", "peers"} {
		om.handlers[tag] = &udpTestOutbound{tag: tag, next: &next, deliveries: deliveries, closed: make(chan uint64, 8)}
	}
	r := new(router.Router)
	config := new(router.Config)
	peerTag := "direct"
	if split {
		peerTag = "peers"
		config.Rule = []*router.RoutingRule{{Protocol: []string{"bittorrent"}, TargetTag: &router.RoutingRule_Tag{Tag: peerTag}}}
	}
	if err := r.Init(ctx, config, nil, om, nil); err != nil {
		t.Fatal(err)
	}
	d := new(dispatcher.DefaultDispatcher)
	if err := d.Init(&dispatcher.Config{}, om, r, udpTestPolicy{}, nil); err != nil {
		t.Fatal(err)
	}
	h := &Handler{ctx: ctx, config: &Config{}, dispatcher: d, tag: "tun", metadata: wayrillAttribution{peers: new(peerIndex)}, sniffingRequest: session.SniffingRequest{Enabled: true}}
	worker := newUdpConnectionHandler(h.HandleConnection, nil)
	worker.wayrill = newWayrillUDPFlows(&h.metadata)
	defer worker.wayrill.close()
	src := net.UDPDestination(net.ParseAddress("10.0.0.1"), 58610)
	dst := net.UDPDestination(net.ParseAddress("198.18.1.1"), 43210)
	syn := append([]byte{0x41}, make([]byte, 19)...)
	data := append([]byte{1}, make([]byte, 49)...)
	syn[3] = 0xff
	data[2] = 1 // SYN connection ID + 1, also the flags in a recursive DNS query
	unrelated := bytes.Clone(data)
	unrelated[3] = 2
	query := []byte(testPeerQuery)
	ping := []byte("d1:ad2:id20:abcdefghij0123456789e1:q4:ping1:t2:aa1:y1:qe")
	for _, p := range [][]byte{query, syn, data, ping, unrelated} {
		worker.HandlePacket(src, dst, buf.FromBytes(p))
	}
	expected := map[string]string{string(query): "direct", string(ping): "direct", string(syn): peerTag, string(data): peerTag, string(unrelated): "direct"}
	sockets := make(map[string]uint64)
	for len(expected) > 0 {
		select {
		case got := <-deliveries:
			if want := expected[got.payload]; want != got.tag {
				t.Fatalf("unexpected dispatch %q, want %q for %x", got.tag, want, got.payload)
			}
			if id, ok := sockets[got.tag]; ok && id != got.association {
				t.Fatalf("reopened %s socket %d as %d", got.tag, id, got.association)
			}
			sockets[got.tag] = got.association
			delete(expected, got.payload)
		case <-time.After(3 * time.Second):
			t.Fatalf("lost packets: %v", expected)
		}
	}
	// A one-question DNS lookup for "ru" with transaction ID 0x4100
	// also passes the stock 20-byte uTP SYN test. It must stay on the
	// ordinary route, even if the socket already carries peer traffic.
	for _, id := range []byte{0x41, 0x01} {
		dns := []byte{id, 0, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 2, 'r', 'u', 0, 0, 1, 0, 1}
		worker.HandlePacket(src, dst, buf.FromBytes(dns))
		select {
		case got := <-deliveries:
			if got.tag != "direct" || got.association != sockets["direct"] {
				t.Fatalf("DNS ID %#02x00 was rerouted to %s on socket %d", id, got.tag, got.association)
			}
		case <-time.After(3 * time.Second):
			t.Fatal("lost DNS query")
		}
	}
	// The first 20 bytes of two separate short datagrams cannot be a SYN.
	shortDst := dst
	shortDst.Port++
	for _, part := range [][]byte{syn[:10], syn[10:]} {
		worker.HandlePacket(src, shortDst, buf.FromBytes(part))
	}
	for range 2 {
		select {
		case got := <-deliveries:
			if got.tag != "direct" {
				t.Fatalf("two datagrams combined into a handshake: %s", got.tag)
			}
		case <-time.After(3 * time.Second):
			t.Fatal("lost short datagram")
		}
	}
	// Replace the rules while both protocols are using the same endpoint.
	// The next uTP data packet has no new SYN and must see the new rule.
	nextTag := "peers"
	if split {
		nextTag = "direct"
	}
	replacement := &router.Config{Rule: []*router.RoutingRule{{Protocol: []string{"bittorrent"}, TargetTag: &router.RoutingRule_Tag{Tag: nextTag}}}}
	if err := r.ReloadRules(replacement, false); err != nil {
		t.Fatal(err)
	}
	worker.HandlePacket(src, dst, buf.FromBytes(data))
	select {
	case got := <-deliveries:
		if got.tag != nextTag || got.association == sockets[got.tag] {
			t.Fatalf("uTP after reload reached %s on socket %d, want a new %s dispatch", got.tag, got.association, nextTag)
		}
	case <-time.After(3 * time.Second):
		t.Fatal("missing uTP continuation after reload")
	}
}

func TestWayrillPeerQueries(t *testing.T) {
	if !isPeerQuery([]byte(testPeerQuery)) {
		t.Fatal("BEP 5 query missed")
	}
	announce := bytes.Replace([]byte(testPeerQuery), []byte("e1:q9:get_peers"), []byte("4:porti8080e5:token3:abce1:q13:announce_peer"), 1)
	implied := bytes.Replace(announce, []byte("4:porti8080e"), []byte("12:implied_porti1e4:porti0e"), 1)
	if !isPeerQuery(announce) || !isPeerQuery(implied) {
		t.Fatal("valid announcement missed")
	}
	for _, b := range [][]byte{
		bytes.Replace(announce, []byte("5:token3:abc"), nil, 1),
		bytes.Replace(announce, []byte("i8080e"), []byte("i65536e"), 1),
		bytes.Replace(announce, []byte("i8080e"), []byte("i8080e4:porti1e"), 1),
		bytes.Replace(announce, []byte("5:token"), []byte("5:token1:a5:token"), 1),
		bytes.Replace(announce, []byte("4:port"), []byte("12:implied_porti2e4:port"), 1),
		[]byte(testPeerQuery + "e"),
		[]byte(testPeerQuery[:len(testPeerQuery)-1]),
		bytes.Replace([]byte(testPeerQuery), []byte("1:a"), []byte("1:r"), 1),
		bytes.Replace([]byte(testPeerQuery), []byte("info_hash"), []byte("other_key"), 1),
		[]byte("d1:ad2:id20:abcdefghij0123456789e1:q4:ping1:t2:aa1:y1:qe"),
	} {
		if isPeerQuery(b) {
			t.Errorf("invalid evidence: %q", b)
		}
	}
}

func TestWayrillPeerEvidence(t *testing.T) {
	synctest.Test(t, func(t *testing.T) {
		m := wayrillAttribution{peers: new(peerIndex), endpoint: "test"}
		src := net.TCPDestination(net.ParseAddress("2001:db8::1"), 55555)
		dst := net.TCPDestination(net.ParseAddress("2001:db8::2"), 31288)
		owner := session.WayrillSocketOwner{PID: 42, Started: 123, Endpoint: 7}
		b := make([]byte, 150)
		for i := range b {
			b[i] = byte(i*71 + 88)
		}
		sniffContext := func(in session.WayrillSocketOwner, target net.Destination) context.Context {
			inbound := session.Inbound{Source: src, WayrillSocketOwner: in}
			inbound.WayrillPeer = m.peers
			ctx := session.ContextWithInbound(context.WithValue(context.Background(), core.XrayKey(1), new(core.Instance)), &inbound)
			return session.ContextWithOutbounds(ctx, []*session.Outbound{{OriginalTarget: target}})
		}
		matches := func(in session.WayrillSocketOwner, target net.Destination, p []byte) bool {
			ctx := sniffContext(in, target)
			sniffer := dispatcher.NewSniffer(ctx)
			result, err := sniffer.Sniff(ctx, p, net.Network_TCP)
			return err == nil && result.Protocol() == "bittorrent"
		}
		if matches(owner, dst, b) {
			t.Fatal("opaque TCP alone matched")
		}
		key := udpFlowKey{src: net.UDPDestination(src.Address, 12345), dst: net.UDPDestination(dst.Address, dst.Port)}
		// The DHT socket has been quiet long enough for its ownership to
		// expire. The TCP opener arrives during revalidation of the query.
		u := newWayrillUDPFlows(&m)
		defer u.attribution.close()
		r := &wayrillUDPRefresh{queue: u.newPendingQueue()}
		defer r.queue.moveWayrillPackets(nil)
		binding := wayrillUDPBinding{until: time.Now().Add(-time.Second), refresh: r}
		u.flows[key] = &udpConn{wayrill: &wayrillUDPFlow{key: key, binding: binding}}
		u.packet(nil, key.src, key.dst, buf.FromBytes([]byte(testPeerQuery)))
		go func() {
			time.Sleep(5 * time.Millisecond)
			r.observation.complete(owner)
		}()
		if !matches(owner, dst, b) {
			t.Fatal("same endpoint and owner missed")
		}
		second := owner
		second.PID++
		m.peers.observe(key, second, session.WayrillUDPEpoch())
		m.peers.begin(key, session.WayrillUDPEpoch()).complete(session.WayrillSocketOwner{})
		if !matches(owner, dst, b) || !matches(second, dst, b) {
			t.Fatal("a second client or failed lookup erased a valid query")
		}
		ctx := sniffContext(owner, dst)
		// Even a verified endpoint may serve ordinary traffic. Don't
		// wait for more bytes when no suffix can make this a peer opening.
		if ok, err := m.peers.SniffPeer(ctx, bytes.Repeat([]byte{'x'}, 48)); ok || err != nil {
			t.Fatal("impossible prefix held for more data")
		}
		sniffer := dispatcher.NewSniffer(ctx)
		for _, n := range []int{3, 12, 51} {
			if _, err := sniffer.Sniff(ctx, b[:n], net.Network_TCP); err != protocol.ErrProtoNeedMoreData {
				t.Fatalf("fragment of %d bytes: %v", n, err)
			}
		}
		if result, err := sniffer.Sniff(ctx, b, net.Network_TCP); err != nil || result.Protocol() != "bittorrent" {
			t.Fatal("missed segmented opening")
		}
		reused := owner
		reused.Started++
		other := dst
		other.Port++
		unrelated := owner
		unrelated.PID += 2
		if matches(reused, dst, b) || matches(unrelated, dst, b) || matches(owner, other, b) ||
			matches(owner, dst, make([]byte, 120)) ||
			matches(owner, dst, append([]byte{22, 3, 1, 0, 150, 1}, b...)) ||
			matches(owner, dst, append([]byte("GET / HTTP/1.1\r\nHost: test.example\r\n\r\n"), b...)) {
			t.Fatal("peer evidence escaped its scope")
		}
		time.Sleep(peerLifetime)
		if matches(owner, dst, b) {
			t.Fatal("stale evidence reused")
		}
	})
}

func TestWayrillPeerAliasSurvivesActiveTransfer(t *testing.T) {
	syn := append([]byte{0x41, 0, 0xff, 0xff}, make([]byte, 16)...)
	data := append([]byte{1}, make([]byte, 19)...)
	reply := bytes.Clone(syn)
	reply[0] = 0x21
	synctest.Test(t, func(t *testing.T) {
		u := newWayrillUDPFlows(&wayrillAttribution{peers: new(peerIndex)})
		defer u.close()
		src := net.UDPDestination(net.ParseAddress("10.0.0.1"), 5000)
		primary := udpFlowKey{src: src, dst: net.UDPDestination(net.ParseAddress("198.18.1.1"), 6000)}
		c := &udpConn{src: src, dst: primary.dst, queue: u.newPendingQueue(), wayrill: &wayrillUDPFlow{key: primary}}
		u.flows[primary] = c
		dst := net.UDPDestination(net.ParseAddress("198.18.1.2"), 7000)
		id, ok := utpStream(syn, false)
		if !ok {
			t.Fatal("expected valid SYN")
		}
		peer := udpFlowKey{src: src, dst: dst, utp: id}
		other := udpFlowKey{src: src, dst: dst}
		u.addAliasLocked(peer, c, wayrillUDPBinding{})
		u.addAliasLocked(other, c, wayrillUDPBinding{})
		time.Sleep(wayrillUDPAliasTTL * 2 / 3)
		u.packet(nil, src, dst, buf.FromBytes(data))
		time.Sleep(wayrillUDPAliasTTL * 2 / 3)
		if found, _ := u.lookupLocked(other, time.Now()); found != nil {
			t.Fatal("extended unrelated UDP lease")
		}
		if key, _ := u.replyBindingLocked(c, dst, reply, time.Now()); key != peer {
			t.Fatal("lost active connection after ID wrap or alias expiry")
		}
	})
}

func TestWayrillPeerOwnershipBeforeAdmission(t *testing.T) {
	synctest.Test(t, func(t *testing.T) {
		m := &wayrillAttribution{peers: new(peerIndex), endpoint: "test"}
		u := newWayrillUDPFlows(m)
		defer u.close()
		src := net.UDPDestination(net.ParseAddress("10.0.0.1"), 55000)
		dst := net.UDPDestination(net.ParseAddress("198.18.1.2"), 6901)
		key := udpFlowKey{src: src, dst: dst}
		owner := session.WayrillSocketOwner{PID: 41, Started: 71, Endpoint: 82}
		incoming := make(chan *udpConn, 1)
		worker := newUdpConnectionHandler(func(conn net.Conn, _ net.Destination) { incoming <- conn.(*udpConn) }, nil)
		worker.wayrill = u
		worker.HandlePacket(src, dst, buf.FromBytes([]byte(testPeerQuery)))
		q := <-incoming
		in := &session.Inbound{Source: src, WayrillSocketOwner: owner}
		if !u.attributed(q, in) {
			t.Fatal("failed initial attribution")
		}
		// No routing decision or QoS slot yet. TCP can use the verified observation.
		if !m.peers.known(context.Background(), peerKey{key.endpoint(), owner.PID, owner.Started}) {
			t.Fatal("verified query waiting for dispatch")
		}

		// With DHT off a client can still try uTP first, then fall back
		// to encrypted TCP when UDP is blocked. Only a SYN counts.
		retry := dst
		retry.Port++
		peer := peerKey{peerEndpoint{src.Address, retry.Address, retry.Port}, owner.PID, owner.Started}
		send := func(kind byte) *udpConn {
			packet := make([]byte, 20)
			packet[0] = kind
			worker.HandlePacket(src, retry, buf.FromBytes(packet))
			c := <-incoming
			if !u.attributed(c, in) {
				t.Fatal("failed to attribute retry candidate")
			}
			return c
		}
		send(0x01).Close()
		if m.peers.known(context.Background(), peer) {
			t.Fatal("unrecognized datagram promoted TCP")
		}
		send(0x41).Close()
		time.Sleep(4 * time.Second)
		if !m.peers.known(context.Background(), peer) {
			t.Fatal("lost uTP evidence after failed connection")
		}

		// A former peer and the new socket use exactly the same addresses and ID.
		// A changed Windows endpoint invalidates the old stream even in the same process.
		stream := key
		stream.utp = 1<<16 | 1
		u.retirePeer(stream, &wayrillUDPBinding{origin: src, owner: owner})
		data := append([]byte{1, 0, 0, 1}, make([]byte, 16)...)
		worker.HandlePacket(src, dst, buf.FromBytes(data))
		resumed := <-incoming
		in.WayrillSocketOwner.Endpoint++
		if u.attributed(resumed, in) {
			t.Fatal("new socket inherited retired peer's classification")
		}
		resumed.Close()
		u.retirePeer(stream, &wayrillUDPBinding{origin: src, owner: owner})
		time.Sleep(peerLifetime)
		if got, _, _ := u.packetBindingLocked(stream, false, time.Now()); got != key {
			t.Fatal("retired connection ID outlived grace period")
		}
	})
}
