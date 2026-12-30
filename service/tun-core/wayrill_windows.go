//go:build windows

// Wayrill TUN attribution bridge. Applied only to the pinned private TUN worker.
package tun

import (
	"bufio"
	"bytes"
	"context"
	"crypto/hmac"
	"crypto/rand"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"io"
	stdnet "net"
	"net/netip"
	"os"
	"strconv"
	"strings"
	"time"

	"github.com/xtls/xray-core/common/net"
	"github.com/xtls/xray-core/common/session"
)

// Only the service sets this after proving owned addresses/routes/MTU.
// Gateway remains in the packet stack's configuration on every start.
func wayrillReuseAdapterSettings() bool {
	return os.Getenv("WAYRILL_TUN_REUSE_SETTINGS") == "1"
}

// A dedicated capture process owns this reader. Signal its supervisor through
// the same exit path it uses to recover a failed worker.
func wayrillEndCapture(err error) {
	fmt.Fprintln(os.Stderr, "TUN packet reader failed:", err)
	os.Exit(74)
}

type wayrillQuery struct {
	Network                 string `json:"network"`
	Source                  string `json:"source"`
	SourcePort              uint16 `json:"sourcePort"`
	Destination             string `json:"destination"`
	DestinationPort         uint16 `json:"destinationPort"`
	IncludeApplicationProof bool   `json:"includeApplicationProof,omitempty"`
}

type wayrillIdentity struct {
	Mask             string                     `json:"mask"`
	ApplicationProof json.RawMessage            `json:"applicationProof,omitempty"`
	SocketOwner      session.WayrillSocketOwner `json:"socketOwner,omitempty"`
	Origin           *struct {
		Source     string `json:"source"`
		SourcePort uint16 `json:"sourcePort"`
	} `json:"origin,omitempty"`
}

type wayrillAuthenticatedRequest struct {
	Nonce   string `json:"nonce"`
	Payload string `json:"payload"`
	Auth    string `json:"auth"`
}

type wayrillAuthenticatedResponse struct {
	Payload json.RawMessage `json:"payload"`
	Auth    string          `json:"auth"`
}

type wayrillResponseAuthenticator struct {
	key         [32]byte
	nonce       [32]byte
	requestAuth [32]byte
}

const wayrillAuthenticationKeyDomain = "wayrill-tun-attribution-key-v1\x00"
const wayrillRequestAuthDomain = "wayrill-tun-attribution-request-v1\x00"
const wayrillResponseAuthDomain = "wayrill-tun-attribution-response-v1\x00"
const wayrillRoutingIdentityDomain = "wayrill-tun-routing-identity-v1\x00"

// Each inbound owns one immutable launch configuration. The packet stack
// shares it with UDP revalidation, never the observations of a live socket.
type wayrillAttribution struct {
	peers    *peerIndex
	priority *trafficPriority
	batches  *wayrillBatcher
	pressure flowPressure
	shared   bool
	prefix   netip.Prefix
	endpoint string
	secret   [32]byte
	width    int
	natTag   string
	suffix   string
}

func loadWayrillAttribution(tag string) (wayrillAttribution, error) {
	var m wayrillAttribution
	priority, err := workerPriority()
	if err != nil {
		return m, err
	}
	m.priority = priority
	// The dedicated sharing channel is authoritative even if a translated
	// source looks local or the host observer is unavailable.
	if sharedInbound(tag) {
		m.shared = true
		return m, nil
	}
	raw := os.Getenv("WAYRILL_TUN_METADATA")
	if raw == "" {
		return m, nil
	}
	local, scope, scoped := strings.Cut(raw, "|")
	if scoped {
		prefix, err := netip.ParsePrefix(scope)
		if err != nil || prefix.Bits() != 64 || !prefix.Addr().Is6() || prefix.Addr().As16()[0] != 0xfd || prefix != prefix.Masked() {
			return m, fmt.Errorf("invalid TUN shared scope")
		}
		m.prefix = prefix
		if local == "" {
			return m, nil
		}
	}

	fields := strings.Split(local, ":")
	if (len(fields) != 4 && len(fields) != 5) || fields[0] != "127.0.0.1" {
		return m, fmt.Errorf("invalid TUN attribution endpoint")
	}
	port, err := strconv.ParseUint(fields[1], 10, 16)
	if err != nil || port == 0 {
		return m, fmt.Errorf("invalid TUN attribution port")
	}
	secret, err := decodeWayrillHex32(fields[2])
	if err != nil {
		return m, fmt.Errorf("invalid TUN attribution endpoint")
	}
	width, err := strconv.Atoi(fields[3])
	if err != nil || width < 1 || width > 192 {
		return m, fmt.Errorf("invalid TUN attribution width")
	}
	if len(fields) == 5 {
		if fields[4] != "wr-n" && fields[4] != "wayrill-runtime-nat" {
			return m, fmt.Errorf("invalid TUN NAT tag")
		}
		m.natTag = fields[4]
	}
	m.endpoint = fields[0] + ":" + fields[1]
	m.secret = secret
	m.width = width
	identity := wayrillMAC(secret, wayrillRoutingIdentityDomain)
	m.suffix = hex.EncodeToString(identity[:24])
	return m, nil
}

func (m *wayrillAttribution) sharedClient(source net.Destination) bool {
	if !source.Address.Family().IsIP() {
		return false
	}
	src, ok := netip.AddrFromSlice(source.Address.IP())
	return ok && m.prefix.Contains(src.Unmap()) && src != m.prefix.Addr() && src != m.prefix.Addr().Next()
}

// A failed observation must never degrade to an ordinary unmatched route.
func (m *wayrillAttribution) identity(ctx context.Context, source, destination net.Destination, inbound *session.Inbound) (string, error) {
	if m.shared {
		if inbound != nil {
			inbound.WayrillShared = true
		}
		return "", nil
	}
	if m.prefix.IsValid() {
		if source.Address == nil {
			return "", fmt.Errorf("missing TUN source")
		}
		if m.sharedClient(source) {
			if inbound != nil {
				inbound.WayrillShared = true
			}
			return "wr-ics6", nil
		}
	}
	if m.endpoint == "" {
		return "", nil
	}

	network := "tcp"
	if destination.Network == net.Network_UDP {
		network = "udp"
	}
	// The bridge carries IP literals, not URI authorities. Xray Address.String
	// adds brackets to IPv6, which is not a parseable literal at the receiver.
	if source.Address == nil || destination.Address == nil || !source.Address.Family().IsIP() || !destination.Address.Family().IsIP() {
		return "", fmt.Errorf("TUN attribution requires IP endpoints")
	}
	request := wayrillQuery{
		Network:                 network,
		Source:                  source.Address.IP().String(),
		SourcePort:              uint16(source.Port),
		Destination:             destination.Address.IP().String(),
		DestinationPort:         uint16(destination.Port),
		IncludeApplicationProof: inbound != nil,
	}

	started := time.Now()
	count(m.pressure.waiting, 1)
	var response wayrillIdentity
	var err error
	if batcher, ok := ctx.Value(wayrillUDPBatchKey{}).(*wayrillBatcher); ok && network == "udp" {
		queues := batcher.udp
		if batcher.dns.first != nil && dnsPort(request.DestinationPort) {
			queues = batcher.dns
		} else if batcher.interactive.first != nil && m.priority.level(false, "", request.DestinationPort) == high {
			// Only a scheduling hint. Admission uses the verified application.
			queues = batcher.interactive
		}
		response, err = batcher.lookup(ctx, m.endpoint, m.secret, request, queues)
	} else if network == "tcp" && m.batches != nil && inbound != nil {
		level := m.priority.level(false, "", request.DestinationPort)
		response, err = m.batches.lookup(ctx, m.endpoint, m.secret, request, m.batches.tcp[level])
	} else {
		err = wayrillAttributionExchange(ctx, m.endpoint, m.secret, request, func(reader *bufio.Reader, auth wayrillResponseAuthenticator) error {
			return readWayrillIdentity(reader, auth, &response)
		})
	}
	elapsed := time.Since(started)
	m.pressure.observed(elapsed, err)
	if m.priority != nil {
		gate := &m.priority.streams
		if network == "udp" {
			gate = &m.priority.datagrams
		}
		gate.lookup(elapsed, err != nil)
	}
	if err != nil {
		return "", fmt.Errorf("TUN flow attribution unresolved: %w", err)
	}
	value := response.Mask
	if len(value) != m.width || strings.Trim(value, "0123456789abcdef") != "" {
		return "", fmt.Errorf("invalid TUN attribution response")
	}
	if response.Origin != nil {
		origin, err := netip.ParseAddr(response.Origin.Source)
		origin = origin.Unmap()
		wire, ok := netip.AddrFromSlice(source.Address.IP())
		if err != nil || !ok || origin.Zone() != "" || origin.IsUnspecified() || origin.IsMulticast() || origin.IsLoopback() || origin.Unmap().Is4() != wire.Unmap().Is4() || response.Origin.SourcePort == 0 || strings.Trim(value, "0") != "" {
			return "", fmt.Errorf("invalid TUN NAT identity")
		}
		if inbound != nil {
			// Change routing context only; the packet stack retains NAT wire endpoints.
			inbound.Source = net.Destination{Network: source.Network, Address: net.IPAddress(origin.Unmap().AsSlice()), Port: net.Port(response.Origin.SourcePort)}
			if m.natTag != "" {
				inbound.Tag = m.natTag
			}
		}
		return "wr-nat", nil
	}
	if inbound != nil && len(response.ApplicationProof) != 0 && !bytes.ContainsAny(response.ApplicationProof, "\r\n") {
		inbound.WayrillApplicationProof = string(response.ApplicationProof)
	}
	if inbound != nil {
		inbound.WayrillSocketOwner = response.SocketOwner
		inbound.WayrillResolver = m
	}
	return "wr-" + value + "-" + m.suffix, nil
}

// The resolver may run under a different Windows account. Ask the same
// authenticated helper that verified the flow, without elevating the core.
func (m *wayrillAttribution) ListenerOwner(ctx context.Context, dest net.Destination) session.WayrillSocketOwner {
	ctx, cancel := context.WithTimeout(ctx, 150*time.Millisecond)
	defer cancel()
	request := struct {
		Listener string `json:"listener"`
		TCP      bool   `json:"tcp"`
	}{dest.NetAddr(), dest.Network == net.Network_TCP}
	var owner session.WayrillSocketOwner
	err := wayrillAttributionExchange(ctx, m.endpoint, m.secret, request, func(r *bufio.Reader, auth wayrillResponseAuthenticator) error {
		return readWayrillIdentity(r, auth, &owner)
	})
	if err != nil {
		return session.WayrillSocketOwner{}
	}
	return owner
}

func wayrillMAC(secret [32]byte, domain string, fields ...[]byte) [32]byte {
	mac := hmac.New(sha256.New, secret[:])
	_, _ = io.WriteString(mac, domain)
	for _, field := range fields {
		_, _ = mac.Write(field)
	}
	var result [32]byte
	copy(result[:], mac.Sum(nil))
	return result
}

func decodeWayrillHex32(value string) ([32]byte, error) {
	var decoded [32]byte
	if len(value) != hex.EncodedLen(len(decoded)) {
		return decoded, fmt.Errorf("invalid authentication length")
	}
	if _, err := hex.Decode(decoded[:], []byte(value)); err != nil {
		return decoded, err
	}
	return decoded, nil
}

func newWayrillAuthenticatedRequest(secret [32]byte, request any) (wayrillAuthenticatedRequest, wayrillResponseAuthenticator, error) {
	var nonce [32]byte
	if _, err := rand.Read(nonce[:]); err != nil {
		return wayrillAuthenticatedRequest{}, wayrillResponseAuthenticator{}, fmt.Errorf("TUN attribution random source failed: %w", err)
	}
	payload, err := json.Marshal(request)
	if err != nil {
		return wayrillAuthenticatedRequest{}, wayrillResponseAuthenticator{}, err
	}
	key := wayrillMAC(secret, wayrillAuthenticationKeyDomain)
	requestAuth := wayrillMAC(key, wayrillRequestAuthDomain, nonce[:], payload)
	return wayrillAuthenticatedRequest{
		Nonce:   hex.EncodeToString(nonce[:]),
		Payload: string(payload),
		Auth:    hex.EncodeToString(requestAuth[:]),
	}, wayrillResponseAuthenticator{key: key, nonce: nonce, requestAuth: requestAuth}, nil
}

// An observer stream belongs to exactly one sequential batch worker. Only the
// transport survives a successful exchange. Every request has its own proof.
type observerStream struct {
	conn    stdnet.Conn
	reader  *bufio.Reader
	stop    func() bool
	address string
	secret  [32]byte
}

func (s *observerStream) close() {
	if s.conn != nil {
		s.stop()
		s.conn.Close()
		*s = observerStream{}
	}
}

func wayrillAttributionExchange(ctx context.Context, addr string, secret [32]byte, request any, read func(*bufio.Reader, wayrillResponseAuthenticator) error) error {
	var stream observerStream
	defer stream.close()
	return stream.exchange(ctx, addr, secret, request, read)
}

func (s *observerStream) exchange(ctx context.Context, addr string, secret [32]byte, request any, read func(*bufio.Reader, wayrillResponseAuthenticator) error) (err error) {
	if s.address != addr || s.secret != secret {
		s.close()
	}
	authenticated, responseAuth, err := newWayrillAuthenticatedRequest(secret, request)
	if err != nil {
		return err
	}
	if s.conn == nil {
		dialer := stdnet.Dialer{Timeout: 1800 * time.Millisecond}
		conn, err := dialer.DialContext(ctx, "tcp", addr)
		if err != nil {
			return fmt.Errorf("TUN attribution unavailable: %w", err)
		}
		s.conn, s.address, s.secret = conn, addr, secret
		s.reader = bufio.NewReaderSize(conn, 8192)
		s.stop = context.AfterFunc(ctx, func() { conn.Close() })
	}
	// An incomplete response can mean deliberately withheld ownership.
	// Discard the stream on any error and never replay the batch.
	defer func() {
		if err != nil || s.reader.Buffered() != 0 {
			s.close()
		}
	}()
	if err = s.conn.SetDeadline(time.Now().Add(1800 * time.Millisecond)); err != nil {
		return err
	}
	if err = json.NewEncoder(s.conn).Encode(authenticated); err != nil {
		return err
	}
	return read(s.reader, responseAuth)
}

func readWayrillIdentity(reader *bufio.Reader, auth wayrillResponseAuthenticator, into any) error {
	line, err := reader.ReadSlice('\n')
	if err != nil {
		return err
	}
	var response wayrillAuthenticatedResponse
	if err := decodeWayrillJSON(line, &response); err != nil {
		return fmt.Errorf("invalid TUN authenticated response: %w", err)
	}
	if len(response.Payload) == 0 {
		return fmt.Errorf("missing TUN identity response")
	}
	provided, err := decodeWayrillHex32(response.Auth)
	if err != nil {
		return fmt.Errorf("invalid TUN response authentication")
	}
	expected := wayrillMAC(auth.key, wayrillResponseAuthDomain, auth.nonce[:], auth.requestAuth[:], response.Payload)
	if !hmac.Equal(provided[:], expected[:]) {
		return fmt.Errorf("invalid TUN response authentication")
	}
	if err := decodeWayrillJSON(response.Payload, into); err != nil {
		return fmt.Errorf("invalid TUN identity response: %w", err)
	}
	return nil
}

func decodeWayrillJSON(value []byte, into any) error {
	decoder := json.NewDecoder(bytes.NewReader(value))
	decoder.DisallowUnknownFields()
	if err := decoder.Decode(into); err != nil {
		return err
	}
	if err := decoder.Decode(new(any)); err != io.EOF {
		return fmt.Errorf("trailing JSON value")
	}
	return nil
}
