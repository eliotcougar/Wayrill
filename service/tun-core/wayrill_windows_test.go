//go:build windows

package tun

import (
	"bufio"
	"bytes"
	"context"
	"crypto/hmac"
	"encoding/json"
	"errors"
	"fmt"
	"github.com/xtls/xray-core/common/net"
	"github.com/xtls/xray-core/common/session"
	stdnet "net"
	"strings"
	"testing"
	"time"
)

func TestWayrillSharingNeverBorrowsLocalProcessIdentity(t *testing.T) {
	t.Setenv("WAYRILL_TUN_METADATA", "broken-observer")
	t.Setenv("WAYRILL_ICS_TAG", "shared")
	for _, source := range []net.Destination{
		net.TCPDestination(net.ParseAddress("192.0.2.3"), 12345),
		net.UDPDestination(net.ParseAddress("192.0.2.3"), 12345),
	} {
		in := &session.Inbound{Tag: "shared"}
		email, err := wayrillProcessIdentity(context.Background(), source, source, in)
		if err != nil || email != "" || !in.WayrillShared {
			t.Fatal("shared traffic was treated as a local application")
		}
		if _, err := wayrillProcessIdentity(context.Background(), source, source, &session.Inbound{Tag: "host"}); err == nil {
			t.Fatal("host traffic bypassed attribution")
		}
	}
}

func TestWayrillSharedUplinkDoesNotOverrideHostDialer(t *testing.T) {
	t.Setenv("WAYRILL_ICS_TAG", "shared")
	t.Setenv("WAYRILL_PACKET_RX", "123")
	if !wayrillOwnsDialer("host") || wayrillOwnsDialer("shared") {
		t.Fatal("dual capture must have exactly one host dialer controller")
	}
	ctx := context.Background()
	w := newWayrillICMP(ctx, &Handler{tag: "shared", config: &Config{AutoOutboundsInterface: "ICS Ethernet"}})
	defer w.close()
	if w.uplink != "ICS Ethernet" {
		t.Fatal("the ICS echo path lost its own uplink")
	}
	t.Setenv("WAYRILL_PACKET_RX", "")
	if !wayrillOwnsDialer("shared") {
		t.Fatal("ICS-only capture must bind router sockets")
	}
}

type failedPacketReader struct {
	Tun
	err error
}

func (r failedPacketReader) ReadPacket([]byte) ([]byte, error) {
	return nil, r.err
}

func TestWayrillCaptureReportsReaderFailureOnlyWhileRunning(t *testing.T) {
	readError := errors.New("Wintun session ended")
	for _, closing := range []bool{false, true} {
		var reported error
		s := &stack{
			tun:           failedPacketReader{err: readError},
			onReadFailure: func(err error) { reported = err },
		}
		if closing {
			if err := s.Close(); err != nil {
				t.Fatal(err)
			}
		}
		s.read()
		if closing && reported != nil || !closing && reported != readError {
			t.Fatalf("closing=%t: unexpected reported fault %v", closing, reported)
		}
	}
}

func TestWayrillAttributionBelongsToInbound(t *testing.T) {
	t.Setenv("WAYRILL_ICS_TAG", "ics")
	t.Setenv("WAYRILL_TUN_METADATA", "|fd28:14:137::/64")
	first, err := loadWayrillAttribution("local")
	if err != nil {
		t.Fatal(err)
	}
	for _, port := range []string{"", "0", "65536", "http"} {
		t.Setenv("WAYRILL_TUN_METADATA", "127.0.0.1:"+port+":"+strings.Repeat("a", 64)+":1")
		if _, err := loadWayrillAttribution("local"); err == nil {
			t.Fatalf("accepted invalid observer port %q", port)
		}
	}
	shared, err := loadWayrillAttribution("ics")
	if err != nil || !shared.shared {
		t.Fatal("shared adapter depends on host metadata")
	}
	t.Setenv("WAYRILL_TUN_METADATA", "")
	next, err := loadWayrillAttribution("local")
	if err != nil {
		t.Fatal(err)
	}
	src := net.UDPDestination(net.ParseAddress("fd28:14:137::2"), 53)
	for _, check := range []struct {
		metadata wayrillAttribution
		email    string
		shared   bool
	}{
		{first, "wr-ics6", true}, {next, "", false}, {shared, "", true},
	} {
		var in session.Inbound
		email, err := check.metadata.identity(context.Background(), src, src, &in)
		if err != nil || email != check.email || in.WayrillShared != check.shared {
			t.Fatalf("unexpected classification: %q shared=%t err=%v", email, in.WayrillShared, err)
		}
	}
}

func wayrillProcessIdentity(ctx context.Context, source, destination net.Destination, inbound *session.Inbound) (string, error) {
	var tag string
	if inbound != nil {
		tag = inbound.Tag
	}
	m, err := loadWayrillAttribution(tag)
	if err != nil {
		return "", err
	}
	return m.identity(ctx, source, destination, inbound)
}

func wayrillProcessEmail(ctx context.Context, source, destination net.Destination) (string, error) {
	return wayrillProcessIdentity(ctx, source, destination, nil)
}

func readWayrillTestRequest(conn stdnet.Conn, secretText string, into any) (wayrillAuthenticatedRequest, wayrillResponseAuthenticator, error) {
	var request wayrillAuthenticatedRequest
	if err := json.NewDecoder(conn).Decode(&request); err != nil {
		return request, wayrillResponseAuthenticator{}, err
	}
	secret, err := decodeWayrillHex32(secretText)
	if err != nil {
		return request, wayrillResponseAuthenticator{}, err
	}
	nonce, err := decodeWayrillHex32(request.Nonce)
	if err != nil {
		return request, wayrillResponseAuthenticator{}, err
	}
	requestAuth, err := decodeWayrillHex32(request.Auth)
	if err != nil {
		return request, wayrillResponseAuthenticator{}, err
	}
	key := wayrillMAC(secret, wayrillAuthenticationKeyDomain)
	expected := wayrillMAC(key, wayrillRequestAuthDomain, nonce[:], []byte(request.Payload))
	if !hmac.Equal(requestAuth[:], expected[:]) {
		return request, wayrillResponseAuthenticator{}, fmt.Errorf("invalid test request authentication")
	}
	if err := decodeWayrillJSON([]byte(request.Payload), into); err != nil {
		return request, wayrillResponseAuthenticator{}, err
	}
	return request, wayrillResponseAuthenticator{key: key, nonce: nonce, requestAuth: requestAuth}, nil
}

func wayrillTestResponse(payload []byte, auth wayrillResponseAuthenticator) []byte {
	proof := wayrillMAC(auth.key, wayrillResponseAuthDomain, auth.nonce[:], auth.requestAuth[:], payload)
	return []byte(fmt.Sprintf("{\"payload\":%s,\"auth\":\"%x\"}\n", payload, proof))
}

func writeWayrillTestResponse(conn stdnet.Conn, auth wayrillResponseAuthenticator, value any) error {
	payload, err := json.Marshal(value)
	if err != nil {
		return err
	}
	_, err = conn.Write(wayrillTestResponse(payload, auth))
	return err
}

func wayrillTestRoutingSuffix(secretText string) string {
	secret, _ := decodeWayrillHex32(secretText)
	identity := wayrillMAC(secret, wayrillRoutingIdentityDomain)
	return fmt.Sprintf("%x", identity[:24])
}

func TestWayrillAttributionIsBoundedAndNeverUsesFallbackOnFailure(t *testing.T) {
	for _, response := range []string{"3", "0", "", "invalid", "33"} {
		t.Run("mask-"+response, func(t *testing.T) {
			listener, err := stdnet.Listen("tcp", "127.0.0.1:0")
			if err != nil {
				t.Fatal(err)
			}
			defer listener.Close()
			auth := strings.Repeat("a", 64)
			t.Setenv("WAYRILL_TUN_METADATA", listener.Addr().String()+":"+auth+":1")
			done := make(chan wayrillQuery, 1)
			go func() {
				conn, err := listener.Accept()
				if err != nil {
					return
				}
				defer conn.Close()
				conn.SetDeadline(time.Now().Add(time.Second))
				var query wayrillQuery
				_, responseAuth, err := readWayrillTestRequest(conn, auth, &query)
				if err != nil {
					return
				}
				done <- query
				_ = writeWayrillTestResponse(conn, responseAuth, map[string]any{
					"mask":             response,
					"applicationProof": json.RawMessage(`{"owner":{"name":"opera.exe","pid":300},"matches":[]}`),
				})
			}()
			source := net.TCPDestination(net.ParseAddress("192.0.2.3"), net.Port(54321))
			target := net.UDPDestination(net.ParseAddress("203.0.113.10"), net.Port(53))
			inbound := new(session.Inbound)
			email, err := wayrillProcessIdentity(context.Background(), source, target, inbound)
			if response == "3" || response == "0" {
				if err != nil || email != "wr-"+response+"-"+wayrillTestRoutingSuffix(auth) {
					t.Fatalf("%q %v", email, err)
				}
				if !strings.Contains(inbound.WayrillApplicationProof, "opera.exe") {
					t.Fatal("dispatcher context lost application evidence")
				}
			} else if err == nil || email != "" {
				t.Fatalf("malformed attribution became fallback: %q", email)
			}
			query := <-done
			if query.Source != "192.0.2.3" || query.SourcePort != 54321 || query.Destination != "203.0.113.10" || query.DestinationPort != 53 || query.Network != "udp" || !query.IncludeApplicationProof {
				t.Fatalf("flow metadata lost: %+v", query)
			}
		})
	}
}

func TestWayrillReplacementListenerCannotForgeRoutingIdentity(t *testing.T) {
	listener, err := stdnet.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer listener.Close()
	secret := strings.Repeat("a", 64)
	t.Setenv("WAYRILL_TUN_METADATA", listener.Addr().String()+":"+secret+":1:wr-n")
	observed := make(chan wayrillAuthenticatedRequest, 1)
	go func() {
		conn, err := listener.Accept()
		if err != nil {
			return
		}
		defer conn.Close()
		var request wayrillAuthenticatedRequest
		if json.NewDecoder(conn).Decode(&request) != nil {
			return
		}
		observed <- request
		_, _ = conn.Write([]byte(`{"payload":{"mask":"0","origin":{"source":"172.30.187.151","sourcePort":53000}},"auth":"` + strings.Repeat("0", 64) + `"}` + "\n"))
	}()
	wire := net.TCPDestination(net.ParseAddress("10.90.0.1"), 50001)
	inbound := session.Inbound{Source: wire, Tag: "host-tun"}
	identity, err := wayrillProcessIdentity(context.Background(), wire, net.TCPDestination(net.ParseAddress("203.0.113.1"), 443), &inbound)
	if err == nil || identity != "" || inbound.Tag != "host-tun" || inbound.Source != wire {
		t.Fatal("replacement listener changed routing metadata without a response proof")
	}
	request := <-observed
	if request.Auth == secret || strings.Contains(request.Payload, secret) {
		t.Fatal("request disclosed the per-runtime response key")
	}
}

func TestWayrillResponseAuthenticationBindsNonceAndPayload(t *testing.T) {
	secret := [32]byte{1}
	key := wayrillMAC(secret, wayrillAuthenticationKeyDomain)
	requestPayload := []byte(`{"network":"tcp"}`)
	first := wayrillResponseAuthenticator{key: key, nonce: [32]byte{2}}
	first.requestAuth = wayrillMAC(key, wayrillRequestAuthDomain, first.nonce[:], requestPayload)
	second := wayrillResponseAuthenticator{key: key, nonce: [32]byte{3}, requestAuth: first.requestAuth}
	original := []byte(`{"mask":"0"}`)
	for name, line := range map[string][]byte{
		"replayed nonce": wayrillTestResponse(original, first),
		"mutated mask": func() []byte {
			proof := wayrillMAC(key, wayrillResponseAuthDomain, first.nonce[:], first.requestAuth[:], original)
			return []byte(fmt.Sprintf("{\"payload\":{\"mask\":\"1\"},\"auth\":\"%x\"}\n", proof))
		}(),
	} {
		t.Run(name, func(t *testing.T) {
			auth := first
			if name == "replayed nonce" {
				auth = second
			}
			var identity wayrillIdentity
			if readWayrillIdentity(bufio.NewReader(bytes.NewReader(line)), auth, &identity) == nil {
				t.Fatal("accepted a response outside its authenticated request")
			}
		})
	}
}

func TestWayrillAttributionRequiresValidPrivateEndpoint(t *testing.T) {
	for _, endpoint := range []string{"remote:53:secret:1", "127.0.0.1:1:short:1", "127.0.0.1:1:" + strings.Repeat("g", 64) + ":1", "127.0.0.1:1:" + strings.Repeat("a", 64) + ":193"} {
		t.Setenv("WAYRILL_TUN_METADATA", endpoint)
		email, err := wayrillProcessEmail(context.Background(), net.Destination{}, net.Destination{})
		if err == nil || email != "" {
			t.Fatal("accepted invalid private endpoint")
		}
	}
}
func TestWayrillAttributionCancellationClosesPendingRead(t *testing.T) {
	listener, _ := stdnet.Listen("tcp", "127.0.0.1:0")
	defer listener.Close()
	t.Setenv("WAYRILL_TUN_METADATA", listener.Addr().String()+":"+strings.Repeat("a", 64)+":1")
	go func() {
		c, e := listener.Accept()
		if e == nil {
			defer c.Close()
			bufio.NewReader(c).ReadBytes('\n')
			time.Sleep(300 * time.Millisecond)
		}
	}()
	ctx, cancel := context.WithTimeout(context.Background(), 40*time.Millisecond)
	defer cancel()
	start := time.Now()
	_, err := wayrillProcessEmail(ctx, net.TCPDestination(net.ParseAddress("192.0.2.1"), 1), net.TCPDestination(net.ParseAddress("203.0.113.1"), 80))
	if err == nil || time.Since(start) > 250*time.Millisecond {
		t.Fatal("cancelled attribution remained blocked")
	}
}

func TestWayrillSharedIPv6NeverUsesHostProcessAttribution(t *testing.T) {
	for _, test := range []struct{ source, want string }{{"fd28:14:137::2", "wr-ics6"}, {"fd28:14:137::abcd", "wr-ics6"}, {"fd28:14:137::1", ""}, {"fd28:14:137::", ""}, {"fd28:14:138::2", ""}, {"192.168.137.20", ""}} {
		t.Setenv("WAYRILL_TUN_METADATA", "|fd28:14:137::/64")
		value, err := wayrillProcessEmail(context.Background(), net.TCPDestination(net.ParseAddress(test.source), 54321), net.TCPDestination(net.ParseAddress("2001:db8::1"), 443))
		if err != nil || value != test.want {
			t.Fatalf("source %s: %q %v", test.source, value, err)
		}
	}
	// An unavailable host attribution endpoint cannot become an empty identity.
	t.Setenv("WAYRILL_TUN_METADATA", "127.0.0.1:1:"+strings.Repeat("a", 64)+":1|fd28:14:137::/64")
	value, err := wayrillProcessEmail(context.Background(), net.TCPDestination(net.ParseAddress("fd28:14:137::abcd"), 1), net.TCPDestination(net.ParseAddress("2001:db8::1"), 443))
	if err != nil || value != "wr-ics6" {
		t.Fatal("shared clients acquired host predicates")
	}
	_, err = wayrillProcessEmail(context.Background(), net.TCPDestination(net.ParseAddress("fd90::2"), 1), net.TCPDestination(net.ParseAddress("2001:db8::1"), 443))
	if err == nil {
		t.Fatal("lost host attribution became fallback")
	}
}
func TestWayrillSharedScopeRejectsInvalidOrOverbroadPrefixes(t *testing.T) {
	for _, prefix := range []string{"::/0", "fd28:14:137::/48", "fd28:14:137::1/64", "2001:db8::/64", "invalid", "fd28:14:137::/64|other"} {
		t.Setenv("WAYRILL_TUN_METADATA", "|"+prefix)
		value, err := wayrillProcessEmail(context.Background(), net.TCPDestination(net.ParseAddress("fd28:14:137::2"), 1), net.TCPDestination(net.ParseAddress("2001:db8::1"), 443))
		if err == nil || value != "" {
			t.Fatalf("accepted %s", prefix)
		}
	}
}

func TestWayrillReuseAdapterSettingsRequiresExplicitServiceFlag(t *testing.T) {
	for _, value := range []string{"", "0", "true", "yes", "1"} {
		t.Setenv("WAYRILL_TUN_REUSE_SETTINGS", value)
		if got := wayrillReuseAdapterSettings(); got != (value == "1") {
			t.Fatalf("reuse for %q = %v", value, got)
		}
	}
}

func TestWayrillAttributionUsesPlainIPLiteralWireFormat(t *testing.T) {
	for _, address := range []string{"192.0.2.3", "fd90:298::1", "::ffff:192.0.2.3"} {
		for _, network := range []string{"tcp", "udp"} {
			t.Run(address+"-"+network, func(t *testing.T) {
				listener, err := stdnet.Listen("tcp", "127.0.0.1:0")
				if err != nil {
					t.Fatal(err)
				}
				defer listener.Close()
				auth := strings.Repeat("a", 64)
				t.Setenv("WAYRILL_TUN_METADATA", listener.Addr().String()+":"+auth+":1")
				done := make(chan wayrillQuery, 1)
				go func() {
					conn, err := listener.Accept()
					if err != nil {
						return
					}
					defer conn.Close()
					conn.SetDeadline(time.Now().Add(time.Second))
					var query wayrillQuery
					_, responseAuth, err := readWayrillTestRequest(conn, auth, &query)
					if err != nil {
						return
					}
					done <- query
					_ = writeWayrillTestResponse(conn, responseAuth, map[string]any{"mask": "1"})
				}()
				source := net.TCPDestination(net.ParseAddress(address), 54321)
				target := net.TCPDestination(net.ParseAddress("2001:db8::1"), 443)
				if network == "udp" {
					target.Network = net.Network_UDP
				}
				email, err := wayrillProcessEmail(context.Background(), source, target)
				if err != nil || email != "wr-1-"+wayrillTestRoutingSuffix(auth) {
					t.Fatalf("%q %v", email, err)
				}
				select {
				case query := <-done:
					if stdnet.ParseIP(query.Source) == nil || stdnet.ParseIP(query.Destination) == nil || query.Source != source.Address.IP().String() || query.Destination != "2001:db8::1" || query.Network != network || query.SourcePort != 54321 || query.DestinationPort != 443 {
						t.Fatalf("invalid bridge endpoints: %+v", query)
					}
				case <-time.After(time.Second):
					t.Fatal("bridge query did not arrive")
				}
			})
		}
	}
}

func TestWayrillNATIdentityChangesOnlyRoutingMetadata(t *testing.T) {
	for _, separate := range []bool{false, true} {
		listener, err := stdnet.Listen("tcp", "127.0.0.1:0")
		if err != nil {
			t.Fatal(err)
		}
		auth := strings.Repeat("a", 64)
		endpoint := listener.Addr().String() + ":" + auth + ":1"
		if separate {
			endpoint += ":wr-n"
		}
		t.Setenv("WAYRILL_TUN_METADATA", endpoint)
		go func() {
			defer listener.Close()
			conn, err := listener.Accept()
			if err != nil {
				return
			}
			defer conn.Close()
			conn.SetDeadline(time.Now().Add(time.Second))
			var query wayrillQuery
			_, responseAuth, err := readWayrillTestRequest(conn, auth, &query)
			if err != nil {
				return
			}
			_ = writeWayrillTestResponse(conn, responseAuth, map[string]any{
				"mask": "0", "origin": map[string]any{"source": "172.30.187.151", "sourcePort": 53000},
			})
		}()
		wire := net.TCPDestination(net.ParseAddress("10.90.0.1"), 50001)
		inbound := session.Inbound{Source: wire, Tag: "host-tun"}
		email, err := wayrillProcessIdentity(context.Background(), wire, net.TCPDestination(net.ParseAddress("203.0.113.1"), 443), &inbound)
		if err != nil || email != "wr-nat" {
			t.Fatalf("%q %v", email, err)
		}
		if inbound.Source.Address.IP().String() != "172.30.187.151" || inbound.Source.Port != 53000 {
			t.Fatalf("lost original source: %+v", inbound.Source)
		}
		wantTag := "host-tun"
		if separate {
			wantTag = "wr-n"
		}
		if inbound.Tag != wantTag || wire.Address.IP().String() != "10.90.0.1" || wire.Port != 50001 {
			t.Fatal("routing tag or actual NAT wire tuple changed")
		}
	}
}

func TestWayrillNATRejectsMalformedIdentity(t *testing.T) {
	for _, response := range []string{
		`{"mask":"1","origin":{"source":"172.30.1.2","sourcePort":12}}`,
		`{"mask":"0","origin":{"source":"127.2.3.4","sourcePort":12}}`,
		`{"mask":"0","origin":{"source":"::ffff:127.2.3.4","sourcePort":12}}`,
		`{"mask":"0","origin":{"source":"2001:db8::2","sourcePort":12}}`,
		`{"mask":"0","origin":{"source":"172.30.1.2","sourcePort":0}}`,
		`{"mask":"0","origin":{"source":"0.0.0.0","sourcePort":12}}`,
		`{"mask":"0","origin":{"source":"224.0.0.1","sourcePort":12}}`,
		`{"mask":"0","origin":{"source":"guest.invalid","sourcePort":12}}`,
		`{"mask":"0","origin":{"source":"172.30.1.2","sourcePort":12,"extra":true}}`,
		`{"mask":"0"} {"mask":"1"}`,
	} {
		t.Run(response, func(t *testing.T) {
			listener, err := stdnet.Listen("tcp", "127.0.0.1:0")
			if err != nil {
				t.Fatal(err)
			}
			defer listener.Close()
			t.Setenv("WAYRILL_TUN_METADATA", listener.Addr().String()+":"+strings.Repeat("a", 64)+":1:wr-n")
			go func() {
				conn, err := listener.Accept()
				if err != nil {
					return
				}
				defer conn.Close()
				conn.SetDeadline(time.Now().Add(time.Second))
				var query wayrillQuery
				_, responseAuth, err := readWayrillTestRequest(conn, strings.Repeat("a", 64), &query)
				if err != nil {
					return
				}
				if strings.Contains(response, "} {") {
					_, _ = conn.Write([]byte(response + "\n"))
				} else {
					_, _ = conn.Write(wayrillTestResponse([]byte(response), responseAuth))
				}
			}()
			wire := net.TCPDestination(net.ParseAddress("10.90.0.1"), 50001)
			inbound := session.Inbound{Source: wire, Tag: "host-tun"}
			email, err := wayrillProcessIdentity(context.Background(), wire, net.TCPDestination(net.ParseAddress("203.0.113.1"), 443), &inbound)
			if err == nil || email != "" || inbound.Tag != "host-tun" || inbound.Source != wire {
				t.Fatal("invalid identity modified routing metadata")
			}
		})
	}
}

// The same tuple can belong to a new process. Reuse the connection, never its
// identity, and reject even a valid reply signed for the previous batch.
func TestWayrillWorkerAuthenticatesEveryBatch(t *testing.T) {
	listener, err := stdnet.Listen("tcp4", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer listener.Close()
	key := strings.Repeat("b", 64)
	secret, _ := decodeWayrillHex32(key)
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	b := &wayrillBatcher{ctx: ctx, cancel: cancel}
	queue := b.start(1, 0, 4, nil, 0)
	defer b.close()
	query := wayrillQuery{Network: "tcp", Source: "127.0.0.1", SourcePort: 4242, Destination: "192.0.2.1", DestinationPort: 443}
	results := make(chan error, 1)
	go func() {
		results <- func() error {
			var previous wayrillResponseAuthenticator
			for _, masks := range [][]string{{"1", "2", "3"}, {"4"}} {
				conn, err := listener.Accept()
				if err != nil {
					return err
				}
				defer conn.Close()
				deadline, _ := ctx.Deadline()
				if err := conn.SetDeadline(deadline); err != nil {
					return err
				}
				for _, mask := range masks {
					var batch struct {
						TCP       [][4]json.RawMessage
						FirstPass bool
						Reuse     bool
					}
					_, proof, err := readWayrillTestRequest(conn, key, &batch)
					if err != nil {
						return err
					}
					if proof.nonce == previous.nonce || !batch.FirstPass || !batch.Reuse || len(batch.TCP) != 1 {
						return fmt.Errorf("expected a fresh authenticated request")
					}
					if mask == "3" {
						proof = previous
					}
					previous = proof
					if err := writeWayrillTestResponse(conn, proof, map[string]any{"index": 0, "identity": wayrillIdentity{Mask: mask}, "reuse": true}); err != nil {
						return err
					}
				}
			}
			return nil
		}()
	}()
	for _, want := range []string{"1", "2", "", "4"} {
		id, err := b.lookup(ctx, listener.Addr().String(), secret, query, queue)
		if (err != nil) != (want == "") || id.Mask != want {
			t.Fatalf("want %q, got %q (%v)", want, id.Mask, err)
		}
	}
	select {
	case err := <-results:
		if err != nil {
			t.Fatal(err)
		}
	case <-ctx.Done():
		t.Fatal(ctx.Err())
	}
}
