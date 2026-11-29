package generation

import (
	"bytes"
	"crypto/tls"
	"errors"
	"io"
	"net/http"
	"net/http/httptrace"
	"sync/atomic"

	"infinite-canvas/backend/internal/outbound"
)

type singleSendBody struct {
	reader *bytes.Reader
	read   atomic.Bool
}

func (b *singleSendBody) Read(p []byte) (int, error) {
	b.read.Store(true)
	return b.reader.Read(p)
}

func (*singleSendBody) Close() error { return nil }

// PrepareSingleSendBody makes a frozen payload available exactly once, even
// when a channel-supplied idempotency header suggests that it can be replayed.
func PrepareSingleSendBody(req *http.Request, body []byte) {
	req.Body = &singleSendBody{reader: bytes.NewReader(body)}
	req.ContentLength = int64(len(body))
	req.GetBody = nil
}

type singleSendVideoTransport struct {
	next    http.RoundTripper
	trace   *transportTrace
	retried *bool
}

func (t singleSendVideoTransport) RoundTrip(req *http.Request) (*http.Response, error) {
	body, ok := req.Body.(*singleSendBody)
	if !ok || req.GetBody != nil {
		return t.next.RoundTrip(req)
	}
	var interrupted atomic.Bool
	handshake := &httptrace.ClientTrace{TLSHandshakeDone: func(_ tls.ConnectionState, err error) {
		interrupted.Store(interruptedHandshake(err))
	}}
	resp, err := t.next.RoundTrip(req.WithContext(httptrace.WithClientTrace(req.Context(), handshake)))
	if err == nil || resp != nil || req.Context().Err() != nil {
		return resp, err
	}
	connected, phase := t.trace.result(err)
	if connected || phase != "tls" || body.read.Load() || !interrupted.Load() {
		return resp, err
	}
	if !interruptedHandshake(err) || outbound.RequestNetworkRoute(req, t.next) != "direct" {
		return resp, err
	}
	// The first handshake never acquired an HTTP connection. The untouched
	// body has a no-op Close and cannot rewind. Both dials share one deadline.
	*t.retried = true
	return t.next.RoundTrip(req.Clone(req.Context()))
}

func interruptedHandshake(err error) bool {
	return errors.Is(err, io.EOF) || errors.Is(err, io.ErrUnexpectedEOF) || outbound.IsConnectionInterrupted(err)
}
