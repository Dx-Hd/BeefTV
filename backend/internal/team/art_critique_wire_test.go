package team

import (
	"context"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync/atomic"
	"testing"

	"infinite-canvas/backend/internal/generation"
)

func artCritiqueWireFixture(serverURL string) artCritiquePrepared {
	return artCritiquePrepared{wire: []byte(`{"model":"vision","stream":false,"messages":[{"role":"user","content":[{"type":"image_url","image_url":{"url":"data:image/png;base64,aW1hZ2U="}}]}],"tool_choice":{"type":"function","function":{"name":"analyze_art_scene"}}}`), config: generation.Config{InterfaceType: "chat-completion", BaseURL: serverURL, APIKey: "fixture-secret"}, resourceID: "fixture-image", contentSHA: strings.Repeat("a", 64), stage: "analyze_art_scene"}
}

func TestArtCritiqueWireBindsRequestAndClaimsBeforeOneSend(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	var calls atomic.Int32
	observed := make(chan struct{ body, authorization string }, 1)
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		calls.Add(1)
		body, _ := io.ReadAll(r.Body)
		observed <- struct{ body, authorization string }{string(body), r.Header.Get("Authorization")}
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{"choices":[{"finish_reason":"tool_calls","message":{"content":null,"tool_calls":[{"id":"fixture-call","type":"function","function":{"name":"analyze_art_scene","arguments":"{\"scene\":{}}"}}]}}]}`))
	}))
	defer server.Close()
	prepared := artCritiqueWireFixture(server.URL)
	_, snapshot, err := artCritiqueWireRequest(context.Background(), prepared)
	if err != nil {
		t.Fatal(err)
	}
	claims := 0
	admit := func() error {
		if claims != 0 {
			return errors.New("already claimed")
		}
		claims++
		return nil
	}
	for _, altered := range []artCritiquePrepared{
		func() artCritiquePrepared {
			value := prepared
			value.wire = append([]byte(nil), prepared.wire...)
			value.wire[2] ^= 1
			return value
		}(),
		func() artCritiquePrepared { value := prepared; value.config.APIKey = "different"; return value }(),
		func() artCritiquePrepared { value := prepared; value.config.BaseURL += "/changed"; return value }(),
		func() artCritiquePrepared {
			value := prepared
			value.contentSHA = strings.Repeat("b", 64)
			return value
		}(),
	} {
		state, _, err := dispatchArtCritiqueWire(context.Background(), altered, snapshot, admit)
		if state != "unclaimed" || !errors.Is(err, ErrGenerationChanged) || calls.Load() != 0 || claims != 0 {
			t.Fatalf("altered request sent: %s %v", state, err)
		}
	}
	if state, _, err := dispatchArtCritiqueWire(context.Background(), prepared, snapshot, nil); state != "unclaimed" || err == nil || calls.Load() != 0 {
		t.Fatalf("missing admission: %s %v", state, err)
	}
	state, result, err := dispatchArtCritiqueWire(context.Background(), prepared, snapshot, admit)
	if err != nil || state != "received" || len(result.ToolCalls) != 1 || result.ToolCalls[0].Function.Name != prepared.stage {
		t.Fatalf("response: %s %+v %v", state, result, err)
	}
	seen := <-observed
	if seen.body != string(prepared.wire) || seen.authorization != "Bearer fixture-secret" || calls.Load() != 1 || claims != 1 {
		t.Fatalf("frozen request did not reach fixture: %+v", seen)
	}
	if state, _, err := dispatchArtCritiqueWire(context.Background(), prepared, snapshot, admit); state != "unclaimed" || err == nil || calls.Load() != 1 {
		t.Fatalf("replayed: %s %v", state, err)
	}
}

func TestArtCritiqueWireCancellationKeepsUnknownAndCannotResend(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	var calls atomic.Int32
	entered, release := make(chan struct{}), make(chan struct{})
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		calls.Add(1)
		_, _ = io.Copy(io.Discard, r.Body)
		close(entered)
		<-release
	}))
	defer server.Close()
	prepared := artCritiqueWireFixture(server.URL)
	_, snapshot, err := artCritiqueWireRequest(context.Background(), prepared)
	if err != nil {
		t.Fatal(err)
	}
	var claimed atomic.Bool
	admit := func() error {
		if !claimed.CompareAndSwap(false, true) {
			return errors.New("already claimed")
		}
		return nil
	}
	ctx, cancel := context.WithCancel(context.Background())
	type outcome struct {
		state string
		err   error
	}
	done := make(chan outcome, 1)
	go func() {
		state, _, err := dispatchArtCritiqueWire(ctx, prepared, snapshot, admit)
		done <- outcome{state, err}
	}()
	<-entered
	cancel()
	result := <-done
	close(release)
	if result.state != "unknown" || result.err == nil || calls.Load() != 1 || !claimed.Load() {
		t.Fatalf("cancelled in flight: %+v", result)
	}
	if state, _, err := dispatchArtCritiqueWire(context.Background(), prepared, snapshot, admit); state != "unclaimed" || err == nil || calls.Load() != 1 {
		t.Fatalf("unknown request replayed: %s %v", state, err)
	}
}

func TestArtCritiqueWireRejectsIncompleteToolResponses(t *testing.T) {
	fallback := `{"choices":[{"finish_reason":"stop","message":{"content":"{\"scene\":{}}"}}]}`
	decoded, err := artCritiqueDecodeResponse([]byte(fallback), "analyze_art_scene")
	if err != nil || decoded.ToolCalls == nil || len(decoded.ToolCalls) != 0 || decoded.Content == "" {
		t.Fatalf("complete JSON fallback: %+v %v", decoded, err)
	}
	for _, raw := range []string{
		`{"choices":[{"finish_reason":"length","message":{"tool_calls":[{"id":"x","type":"function","function":{"name":"analyze_art_scene","arguments":"{}"}}]}}]}`,
		`{"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"x","type":"function","function":{"name":"different","arguments":"{}"}}]}}]}`,
		`{"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"x","type":"function","function":{"name":"analyze_art_scene","arguments":"not-json"}}]}}]}`,
	} {
		if _, err := artCritiqueDecodeResponse([]byte(raw), "analyze_art_scene"); !errors.Is(err, ErrGenerationReview) {
			t.Fatalf("invalid tool response accepted: %s %v", raw, err)
		}
	}
}
