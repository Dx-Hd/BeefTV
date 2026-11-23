package handler

import (
	"context"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/team"
)

func TestTeamTranscriptionRejectsChangedLocalService(t *testing.T) {
	var calls atomic.Int32
	fake := func() *httptest.Server {
		return httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
			calls.Add(1)
			w.WriteHeader(http.StatusInternalServerError)
		}))
	}
	first, second := fake(), fake()
	t.Cleanup(first.Close)
	t.Cleanup(second.Close)
	t.Setenv("CANVAS_WHISPER_BASE_URL", first.URL)
	t.Setenv("CANVAS_FFMPEG_PATH", "")
	f := newTranscriptionHTTPFixture(t)
	f.createCanvas(t, "config-canvas", "config-node")
	request := team.TeamTranscriptionRequest{OperationID: "config-operation", CanvasID: "config-canvas", CanvasRevision: 1, NodeID: "config-node", ResourceID: f.resourceID}
	status, body := f.call(t, "POST", "/api/team/canvases/config-canvas/transcriptions", f.editorToken, request)
	transcriptionHTTPView(t, status, body)
	t.Setenv("CANVAS_WHISPER_BASE_URL", second.URL)
	f.app.StartWorker()
	t.Cleanup(func() {
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		_ = f.app.StopWorker(ctx)
	})
	timeout := time.NewTimer(30 * time.Second)
	defer timeout.Stop()
	ticker := time.NewTicker(100 * time.Millisecond)
	defer ticker.Stop()
	for {
		status, body = f.call(t, "GET", "/api/team/canvases/config-canvas/transcriptions/config-operation", f.editorToken, nil)
		view := transcriptionHTTPView(t, status, body)
		if view.Status == model.TaskStatusFailed {
			if !strings.Contains(view.Error, "本地转写服务配置已变化") || calls.Load() != 0 {
				t.Fatalf("changed service was not fenced: %+v calls=%d", view, calls.Load())
			}
			return
		}
		select {
		case <-timeout.C:
			t.Fatalf("configuration change did not stop task: %+v", view)
		case <-ticker.C:
		}
	}
}
