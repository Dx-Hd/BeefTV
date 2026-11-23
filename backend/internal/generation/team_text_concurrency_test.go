package generation

import (
	"errors"
	"net/http"
	"net/http/httptest"
	"sync/atomic"
	"testing"

	"infinite-canvas/backend/internal/model"
)

func TestTeamTextFenceConcurrentClaimsSendOnce(t *testing.T) {
	entered := make(chan struct{})
	release := make(chan struct{})
	var calls atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		calls.Add(1)
		close(entered)
		<-release
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{"choices":[{"message":{"content":"result"}}]}`))
	}))
	defer server.Close()
	fixture := newTextFenceFixture(t, server.URL)
	done := make(chan error, 1)
	first := fixture.request(t, "测试文本", 100)
	go func() {
		_, _, _, err := InterceptTeamText(first, fixture.repo, nil)
		done <- err
	}()
	<-entered
	if handled, _, _, err := InterceptTeamText(fixture.request(t, "测试文本", 100), fixture.repo, nil); !handled || !errors.Is(err, ErrTeamTextFence) {
		close(release)
		t.Fatalf("concurrent send = %t %v", handled, err)
	}
	if row := fixture.submission(t); row.State != model.TeamTextSending {
		close(release)
		t.Fatalf("in-flight state = %s", row.State)
	}
	close(release)
	if err := <-done; err != nil || calls.Load() != 1 {
		t.Fatalf("first send = %v calls=%d", err, calls.Load())
	}
}
