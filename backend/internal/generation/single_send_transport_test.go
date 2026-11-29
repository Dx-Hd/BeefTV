package generation

import (
	"bytes"
	"context"
	"crypto/tls"
	"crypto/x509"
	"encoding/binary"
	"errors"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"sync/atomic"
	"testing"
	"time"
)

type interruptedHandshakeListener struct {
	net.Listener
	drop    int32
	accepts atomic.Int32
}

func (l *interruptedHandshakeListener) Accept() (net.Conn, error) {
	for {
		conn, err := l.Listener.Accept()
		if err != nil || l.accepts.Add(1) > l.drop {
			return conn, err
		}
		_ = conn.SetReadDeadline(time.Now().Add(3 * time.Second))
		var header [5]byte
		if _, err := io.ReadFull(conn, header[:]); err == nil {
			_, _ = io.CopyN(io.Discard, conn, int64(binary.BigEndian.Uint16(header[3:])))
		}
		_ = conn.Close()
	}
}

func TestSingleSendVideoTLSReconnect(t *testing.T) {
	for _, tc := range []struct {
		name              string
		drops, dials, hit int32
		retried, success  bool
	}{
		{"healthy", 0, 1, 1, false, true},
		{"first-handshake-eof", 1, 2, 1, true, true},
		{"both-handshakes-eof", 2, 2, 0, true, false},
		{"response-lost", 0, 1, 1, false, false},
		{"response-lost-after-recovery", 1, 2, 1, true, false},
		{"untrusted-certificate", 0, 1, 0, false, false},
		{"unmarked-body", 1, 1, 0, false, false},
	} {
		t.Run(tc.name, func(t *testing.T) {
			const payload = "test video submission"
			var hits atomic.Int32
			server := httptest.NewUnstartedServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				hits.Add(1)
				body, err := io.ReadAll(r.Body)
				if err != nil || r.Method != http.MethodPost || string(body) != payload {
					t.Errorf("unexpected HTTP submission: method=%s body=%q err=%v", r.Method, body, err)
				}
				if tc.name == "response-lost" || tc.name == "response-lost-after-recovery" {
					conn, _, err := w.(http.Hijacker).Hijack()
					if err == nil {
						_ = conn.Close()
					}
				}
			}))
			listener := &interruptedHandshakeListener{Listener: server.Listener, drop: tc.drops}
			server.Listener = listener
			server.StartTLS()
			defer server.Close()
			client := server.Client()
			base := client.Transport.(*http.Transport).Clone()
			defer base.CloseIdleConnections()
			if tc.name == "untrusted-certificate" {
				base.TLSClientConfig = &tls.Config{RootCAs: x509.NewCertPool()}
			}
			trace := &transportTrace{}
			retried := false
			client.Transport = singleSendVideoTransport{next: base, trace: trace, retried: &retried}
			client.Timeout = 4 * time.Second
			req, err := http.NewRequest(http.MethodPost, server.URL+"/v1/videos", bytes.NewBufferString(payload))
			if err != nil {
				t.Fatal(err)
			}
			if tc.name != "unmarked-body" {
				PrepareSingleSendBody(req, []byte(payload))
			}
			req.Header.Set("Idempotency-Key", "fixture")
			res, err := client.Do(trace.attach(req))
			if res != nil {
				res.Body.Close()
			}
			dispatched, _ := trace.result(err)
			if (err == nil) != tc.success || retried != tc.retried || listener.accepts.Load() != tc.dials || hits.Load() != tc.hit || dispatched != (tc.hit > 0) {
				t.Fatalf("dials=%d HTTP submissions=%d dispatched=%t retried=%t err=%v", listener.accepts.Load(), hits.Load(), dispatched, retried, err)
			}
		})
	}
}

func TestSingleSendVideoTLSBothInterruptedBeforeDispatch(t *testing.T) {
	t.Setenv("CANVAS_ALLOWED_PRIVATE_UPSTREAM_HOSTS", "127.0.0.1")
	server := httptest.NewUnstartedServer(http.HandlerFunc(func(http.ResponseWriter, *http.Request) { t.Error("unexpected POST") }))
	listener := &interruptedHandshakeListener{Listener: server.Listener, drop: 3}
	server.Listener = listener
	server.StartTLS()
	defer server.Close()
	receipts := &recordingReceipts{}
	ctx, cancel := context.WithTimeout(WithRuntime(context.Background(), Runtime{Receipts: receipts}), 4*time.Second)
	defer cancel()
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, server.URL+"/v1/videos", nil)
	if err != nil {
		t.Fatal(err)
	}
	PrepareSingleSendBody(req, []byte("fixture"))
	claims := 0
	_, _, err = DoBinaryWithDispatchAdmission(req, func() error {
		claims++
		return nil
	})
	var notSent RequestNotSentError
	seen := receipts.snapshot()
	if !errors.As(err, &notSent) || claims != 1 || listener.accepts.Load() != 2 || len(seen) != 1 || !seen[0].TLSHandshakeRetried || seen[0].Dispatched || seen[0].TransportPhase != "tls" {
		t.Fatalf("claims=%d dials=%d evidence=%+v err=%v", claims, listener.accepts.Load(), seen, err)
	}
}
