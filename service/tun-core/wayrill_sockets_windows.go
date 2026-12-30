//go:build windows

package tun

import (
	"context"
	"net"
	"sync"
	"sync/atomic"
	"syscall"
	"time"
)

// WSASocket and closesocket can each pin an OS thread. Share the limits
// across both adapters, reserving independent capacity for each priority.
// Closing a socket must never need a slot held by a new connection.
type socketBudget struct {
	opening, closing chan struct{}
	waiting          atomic.Int32
}

func newSocketBudget() *socketBudget {
	return &socketBudget{opening: make(chan struct{}, 8), closing: make(chan struct{}, 8)}
}

var socketBudgets = [...]*socketBudget{
	background: newSocketBudget(),
	normal:     newSocketBudget(),
	high:       newSocketBudget(),
}

// Absorb a short burst without stalling the scheduler. At the base
// TCP admission rate this is about half a second of unfinished work.
const socketBacklog = backgroundDialLimit / 4

// Keep a stalled Windows call from turning the rate-limited admission
// queue into thousands of already-dispatched dials. Background waits
// for capacity while it still holds its setup slot. Don't reserve the
// socket itself across routing, DNS or a different outbound.
func (b *socketBudget) waitForCapacity(ctx context.Context) error {
	if b.waiting.Load() < socketBacklog {
		return ctx.Err()
	}
	for _, slots := range [...]chan struct{}{b.opening, b.closing} {
		if len(slots) == cap(slots) {
			select {
			case slots <- struct{}{}:
				<-slots
			case <-ctx.Done():
				return ctx.Err()
			}
		}
	}
	return ctx.Err()
}

// For TCP release at Control, after socket creation but before ConnectEx.
// The caller also defers release for errors before Control and UDP binds.
func (b *socketBudget) BeginOpen(ctx context.Context, dialer *net.Dialer) (func(), error) {
	select {
	case b.opening <- struct{}{}:
	default:
		b.waiting.Add(1)
		select {
		case b.opening <- struct{}{}:
		case <-ctx.Done():
			b.waiting.Add(-1)
			return nil, ctx.Err()
		}
		b.waiting.Add(-1)
	}
	if err := ctx.Err(); err != nil {
		<-b.opening
		return nil, err
	}
	release := sync.OnceFunc(func() { <-b.opening })
	if dialer != nil {
		control := dialer.Control
		dialer.Control = func(network, address string, c syscall.RawConn) error {
			release()
			if control != nil {
				return control(network, address, c)
			}
			return nil
		}
	}
	return release, nil
}

// A concurrent reader can be the last reference to the socket. Go on Windows
// waits for that reader to finish closing the descriptor. Keep the slot until
// then, and interrupt pending I/O immediately if cleanup has to queue.
func (b *socketBudget) CloseSocket(conn net.Conn) {
	select {
	case b.closing <- struct{}{}:
	default:
		_ = conn.SetDeadline(time.Now())
		b.waiting.Add(1)
		b.closing <- struct{}{}
		b.waiting.Add(-1)
	}
	_ = conn.Close()
	<-b.closing
}
