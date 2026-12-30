//go:build windows

package tun

import (
	"context"
	"errors"
	"net"
	"os"
	"syscall"
	"testing"
	"testing/synctest"
	"time"
)

func TestWayrillSocketOpenReleasesBeforeConnect(t *testing.T) {
	b := &socketBudget{opening: make(chan struct{}, 1)}
	denied := errors.New("binding rejected")
	d := &net.Dialer{Control: func(network, address string, c syscall.RawConn) error {
		if len(b.opening) != 0 || network != "tcp4" || address != "192.0.2.1:443" {
			t.Fatal("socket slot held across control or endpoint changed")
		}
		return denied
	}}
	done, err := b.BeginOpen(t.Context(), d)
	if err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithCancel(t.Context())
	cancel()
	if _, err = b.BeginOpen(ctx, nil); !errors.Is(err, context.Canceled) {
		t.Fatal("cancelled socket start was admitted")
	}
	if err = d.Control("tcp4", "192.0.2.1:443", nil); !errors.Is(err, denied) {
		t.Fatal("lost interface binding error")
	}
	release, err := b.BeginOpen(t.Context(), nil)
	if err != nil {
		t.Fatal(err)
	}
	done()
	if len(b.opening) != 1 {
		t.Fatal("dial completion released another socket's slot")
	}
	release()
}

func TestWayrillBusyCloseInterruptsOutstandingRead(t *testing.T) {
	listener, err := net.ListenTCP("tcp4", &net.TCPAddr{IP: net.IPv4(127, 0, 0, 1)})
	if err != nil {
		t.Fatal(err)
	}
	defer listener.Close()
	conn, err := net.DialTCP("tcp4", nil, listener.Addr().(*net.TCPAddr))
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	peer, err := listener.AcceptTCP()
	if err != nil {
		t.Fatal(err)
	}
	defer peer.Close()

	b := &socketBudget{closing: make(chan struct{}, 1)}
	b.closing <- struct{}{}
	done := make(chan struct{})
	go func() { b.CloseSocket(conn); close(done) }()
	read := make(chan error, 1)
	go func() { var buf [1]byte; _, err := conn.Read(buf[:]); read <- err }()
	select {
	case err := <-read:
		if !errors.Is(err, os.ErrDeadlineExceeded) {
			t.Errorf("queued close did not interrupt I/O: %v", err)
		}
	case <-time.After(3 * time.Second):
		t.Error("queued close left a reader running")
	}
	<-b.closing
	select {
	case <-done:
		if _, err := conn.Write([]byte{0}); !errors.Is(err, net.ErrClosed) {
			t.Fatalf("socket still open after cleanup: %v", err)
		}
	case <-time.After(3 * time.Second):
		t.Fatal("cleanup did not finish")
	}
}

func TestWayrillSocketPressureBacksUpBeforeDispatch(t *testing.T) {
	synctest.Test(t, func(t *testing.T) {
		b := newSocketBudget()
		for _, busy := range []chan struct{}{b.opening, b.closing} {
			for range cap(busy) {
				busy <- struct{}{}
			}
			if err := b.waitForCapacity(t.Context()); err != nil {
				t.Fatal("a short burst stalled the scheduler")
			}
			b.waiting.Store(socketBacklog)
			ctx, cancel := context.WithCancel(t.Context())
			done := make(chan error, 1)
			go func() { done <- b.waitForCapacity(ctx) }()
			synctest.Wait()
			if len(done) > 0 {
				t.Fatal("congested socket stage admitted another dispatch")
			}
			cancel()
			if err := <-done; !errors.Is(err, context.Canceled) {
				t.Fatal("cancellation did not unblock admission")
			}
			go func() { done <- b.waitForCapacity(t.Context()) }()
			synctest.Wait()
			<-busy
			if err := <-done; err != nil || len(busy) != cap(busy)-1 {
				t.Fatal("admission did not resume or retained a socket slot")
			}
			b.waiting.Store(0)
			for len(busy) != 0 {
				<-busy
			}
		}
	})
}
