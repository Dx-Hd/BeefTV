package outbound

import (
	"context"
	"io"
	"net/http"
	"net/http/httptest"
	"sync/atomic"
	"testing"
	"time"
)

func TestPersonalEgressRejectsLocalDestinations(t *testing.T) {
	var received atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		received.Add(1)
		_, _ = io.WriteString(w, "fixture")
	}))
	defer server.Close()
	release := RestrictPersonalWorkspace("personal-fixture")
	defer release()
	ctx := WithWorkspaceEgress(context.Background(), "personal-fixture")
	for _, raw := range []string{server.URL, "https://127.0.0.1/fixture", "https://10.0.0.1/fixture", "https://169.254.169.254/fixture", "https://100.64.0.1/fixture"} {
		if _, err := ValidateOutboundURLContext(ctx, raw); err == nil {
			t.Fatalf("personal URL accepted: %s", raw)
		}
		for _, client := range []*http.Client{OutboundHTTPClient(time.Second), CustomRelayHTTPClient(time.Second)} {
			req, err := http.NewRequestWithContext(ctx, http.MethodGet, raw, nil)
			if err != nil {
				t.Fatal(err)
			}
			res, err := client.Do(req)
			if err == nil {
				_ = res.Body.Close()
				t.Fatalf("personal connection accepted: %s", raw)
			}
		}
	}
	if received.Load() != 0 {
		t.Fatal("personal request reached the local listener")
	}
	ownerReq, err := http.NewRequestWithContext(WithWorkspaceEgress(context.Background(), "owner-fixture"), http.MethodGet, server.URL, nil)
	if err != nil {
		t.Fatal(err)
	}
	ownerRes, err := OutboundHTTPClient(time.Second).Do(ownerReq)
	if err != nil {
		t.Fatalf("owner local connection failed: %v", err)
	}
	_ = ownerRes.Body.Close()
	if received.Load() != 1 {
		t.Fatal("owner local connection did not reach the listener")
	}
}
