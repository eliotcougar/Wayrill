//go:build windows

package tun

import (
	"bufio"
	"time"
)

// Xray's idle timer can keep thousands of outbound handles after a burst
// of short-lived local sockets. Reclaim only proven closures. Leave NAT,
// shared cones, ambiguous owners and active verifications to normal expiry.
const udpCleanupThreshold = 256

func (f *wayrillUDPFlow) idleLocal(now time.Time) bool {
	b := &f.binding
	return !f.pending && b.owner.PID != 0 && b.owner.Endpoint != 0 &&
		b.refresh == nil && len(f.aliases) == 0 && now.After(b.until)
}

// One bounded check at a time. Stop when the burst drains or a scan
// finds no work. A new local flow can then trigger another check.
func (u *wayrillUDPFlows) checkClosedSockets() {
	defer func() {
		u.mu.Lock()
		u.checkingClosed = false
		u.mu.Unlock()
	}()
	ctx := u.attribution.ctx
	for {
		select {
		case <-ctx.Done():
			return
		case <-time.After(wayrillUDPOwnerTTL):
		}
		u.mu.RLock()
		now := time.Now()
		var candidates []*udpConn
		if len(u.flows) >= udpCleanupThreshold {
			for _, c := range u.flows {
				if c.wayrill.idleLocal(now) {
					candidates = append(candidates, c)
					if len(candidates) == wayrillBatchLimit {
						break
					}
				}
			}
		}
		u.mu.RUnlock()
		if len(candidates) == 0 || !u.retireClosed(candidates) {
			return
		}
	}
}

func (u *wayrillUDPFlows) retireClosed(candidates []*udpConn) bool {
	start := time.Now()
	request := struct {
		UDP         [][4]any `json:"udp"`
		CheckClosed bool     `json:"checkClosed"`
	}{CheckClosed: true}
	for _, c := range candidates {
		request.UDP = append(request.UDP, [4]any{c.src.Address.IP().String(), c.src.Port, c.dst.Address.IP().String(), c.dst.Port})
	}
	var closed []int
	m := u.metadata
	err := wayrillAttributionExchange(u.attribution.ctx, m.endpoint, m.secret, request, func(r *bufio.Reader, auth wayrillResponseAuthenticator) error {
		return readWayrillIdentity(r, auth, &closed)
	})
	if err != nil {
		return false
	}
	for _, i := range closed {
		if i < 0 || i >= len(candidates) {
			return false
		}
	}
	// Windows closesocket can block an OS thread under churn. Bound the
	// actual number of outstanding retirements, not just the cancellation
	// rate. Wait outside the table lock and discard old scan results.
	expiry := time.NewTimer(wayrillUDPOwnerTTL)
	defer expiry.Stop()
	for _, i := range closed {
		select {
		case <-u.attribution.ctx.Done():
			return false
		case <-expiry.C:
			return false
		case u.retiring <- struct{}{}:
		}
		c := candidates[i]
		u.mu.Lock()
		if u.activeLocked(c) && c.wayrill.idleLocal(start) {
			c.wayrill.retiring = true // finish releases the slot exactly once
			u.removeLocked(c)
		} else {
			<-u.retiring
		}
		u.mu.Unlock()
	}
	return len(closed) != 0
}
