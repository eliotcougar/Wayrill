package main

import (
	"bytes"
	"context"
	"encoding/json"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"syscall"
	"testing"
	"time"

	"github.com/xtls/xray-core/common/net"
	"github.com/xtls/xray-core/common/protocol"
	"github.com/xtls/xray-core/common/session"
	"github.com/xtls/xray-core/core"
)

func TestApplicationEvidenceTravelsWithTheChosenRoute(t *testing.T) {
	proof := `{"owner":{"name":"opera.exe","pid":42},"matches":[{"process":{"name":"codex.exe","pid":37},"predicates":[0]}]}`
	logPath := os.Getenv("WAYRILL_TEST_LOG")
	if logPath == "" {
		logPath = filepath.Join(t.TempDir(), "routing.log")
		reader, writer, err := os.Pipe()
		if err != nil {
			t.Fatal(err)
		}
		defer reader.Close()
		defer writer.Close()
		fd := writer.Fd()
		handle := syscall.Handle(fd)
		if err := syscall.SetHandleInformation(handle, syscall.HANDLE_FLAG_INHERIT, syscall.HANDLE_FLAG_INHERIT); err != nil {
			t.Fatal(err)
		}
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		cmd := exec.CommandContext(ctx, os.Args[0], "-test.run=^"+t.Name()+"$")
		cmd.SysProcAttr = &syscall.SysProcAttr{AdditionalInheritedHandles: []syscall.Handle{handle}}
		cmd.Env = append(os.Environ(), "WAYRILL_TEST_LOG="+logPath, "WAYRILL_DECISIONS="+strconv.FormatUint(uint64(fd), 10))
		cmd.Stdout, cmd.Stderr = os.Stdout, os.Stderr
		ack, err := cmd.StdinPipe()
		if err != nil {
			t.Fatal(err)
		}
		if err := cmd.Start(); err != nil {
			t.Fatal(err)
		}
		writer.Close()
		var record struct {
			V                                           int
			Rule, Outbound, Network, Destination, Proof string
		}
		err = json.NewDecoder(reader).Decode(&record)
		ack.Close()
		if childErr := cmd.Wait(); childErr != nil {
			t.Fatal(childErr)
		}
		if err != nil || record.V != 1 || record.Rule != "wrr-app" || record.Outbound != "by-app" || record.Network != "tcp" || record.Destination != "example.test:443" || record.Proof != proof {
			t.Fatalf("unexpected private decision %+v: %v", record, err)
		}
		return
	}
	config, err := json.Marshal(map[string]any{
		"log": map[string]any{"access": "none", "error": logPath, "loglevel": "info"},
		"outbounds": []any{
			map[string]any{"tag": "default", "protocol": "blackhole"},
			map[string]any{"tag": "by-app", "protocol": "blackhole"},
		},
		"routing": map[string]any{"rules": []any{
			map[string]any{"type": "field", "ruleTag": "wrr-app", "user": []string{"regexp:^wr-[13579bdf]-[0-9a-f]{48}$"}, "outboundTag": "by-app"},
		}},
	})
	if err != nil {
		t.Fatal(err)
	}
	instance, err := core.StartInstance("json", config)
	if err != nil {
		t.Fatal(err)
	}
	defer instance.Close()
	ctx := session.ContextWithInbound(context.Background(), &session.Inbound{
		User:                    &protocol.MemoryUser{Email: "wr-1-" + strings.Repeat("a", 48)},
		WayrillApplicationProof: proof,
	})
	conn, err := core.Dial(ctx, instance, net.TCPDestination(net.ParseAddress("example.test"), 443))
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	want := []byte("Hit route rule: [wrr-app] so taking detour [by-app] for [tcp:example.test:443]")
	var output []byte
	for deadline := time.Now().Add(3 * time.Second); time.Now().Before(deadline); time.Sleep(10 * time.Millisecond) {
		output, err = os.ReadFile(logPath)
		if err != nil {
			t.Fatal(err)
		}
		if bytes.Contains(output, []byte("opera.exe")) || bytes.Contains(output, []byte("codex.exe")) {
			t.Fatal("application evidence reached the ordinary log")
		}
		if bytes.Contains(output, want) {
			// Keep the asynchronous writer alive until the parent has read its record.
			_, _ = os.Stdin.Read(make([]byte, 1))
			return
		}
	}
	t.Fatalf("dispatcher decision differed: %s", output)
}
