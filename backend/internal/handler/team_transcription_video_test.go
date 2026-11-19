package handler

import (
	"bytes"
	"context"
	"encoding/binary"
	"encoding/json"
	"io"
	"mime/multipart"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/team"
)

func TestTeamTranscriptionVideoHTTPWorker(t *testing.T) {
	var calls atomic.Int32
	whisper := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		calls.Add(1)
		if r.URL.Path != "/inference" || r.Header.Get("Authorization") != "" {
			http.Error(w, "unexpected", http.StatusBadRequest)
			return
		}
		w.Header().Set("Content-Type", "application/json")
		_, _ = io.WriteString(w, `{"language":"zh","segments":[{"start":0,"end":0.5,"text":"视频字幕"}]}`)
	}))
	t.Cleanup(whisper.Close)
	ffmpeg := transcriptionTestFFmpeg(t)
	t.Setenv("CANVAS_WHISPER_BASE_URL", whisper.URL)
	t.Setenv("CANVAS_FFMPEG_PATH", ffmpeg)
	video := make([]byte, 64)
	binary.BigEndian.PutUint32(video, 24)
	copy(video[4:], "ftypisom")
	copy(video[16:], "isommp42")
	if !strings.Contains(filepath.Base(ffmpeg), "fake-ffmpeg") {
		videoPath := filepath.Join(t.TempDir(), "fixture.mp4")
		command := exec.Command(ffmpeg, "-nostdin", "-v", "error", "-y", "-f", "lavfi", "-i", "color=c=black:s=32x32:r=5:d=1", "-f", "lavfi", "-i", "sine=frequency=440:duration=1", "-shortest", "-c:v", "mpeg4", "-c:a", "aac", videoPath)
		if output, err := command.CombinedOutput(); err != nil {
			t.Fatalf("generate isolated video: %v %s", err, output)
		}
		var err error
		video, err = os.ReadFile(videoPath)
		if err != nil {
			t.Fatal(err)
		}
	}
	f := newTranscriptionHTTPFixture(t)
	var body bytes.Buffer
	form := multipart.NewWriter(&body)
	file, err := form.CreateFormFile("file", "fixture.mp4")
	if err != nil {
		t.Fatal(err)
	}
	_, _ = file.Write(video)
	_ = form.WriteField("kind", "video")
	_ = form.Close()
	req, _ := http.NewRequest(http.MethodPost, f.server.URL+"/api/team/resources", &body)
	req.Header.Set("Authorization", "Bearer "+f.editorToken)
	req.Header.Set("Content-Type", form.FormDataContentType())
	req.Header.Set("X-Idempotency-Key", "fixture-video-upload")
	response, err := http.DefaultClient.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	var uploaded struct {
		Data team.MediaView `json:"data"`
	}
	if response.StatusCode != http.StatusOK || json.NewDecoder(response.Body).Decode(&uploaded) != nil || uploaded.Data.Kind != "video" || !strings.HasPrefix(uploaded.Data.MimeType, "video/") {
		response.Body.Close()
		t.Fatalf("video upload: %d", response.StatusCode)
	}
	response.Body.Close()
	id := uploaded.Data.ID
	asset, _ := json.Marshal(map[string]any{"id": "fixture-video-asset", "kind": "video", "title": "fixture", "coverUrl": "", "tags": []string{}, "data": map[string]any{"storageKey": "resource:" + id, "url": "/api/team/resources/" + id + "/file", "mimeType": uploaded.Data.MimeType, "bytes": len(video), "durationMs": 1000, "width": 32, "height": 32}})
	if _, err := f.workspace.CreateAsset(f.editorToken, asset); err != nil {
		t.Fatal(err)
	}
	canvas, _ := json.Marshal(map[string]any{"id": "video-canvas", "revision": 0, "title": "fixture", "nodes": []any{map[string]any{"id": "video-node", "type": "video", "metadata": map[string]any{"storageKey": "resource:" + id, "assetId": "fixture-video-asset"}}}, "connections": []any{}})
	if _, err := f.workspace.CreateCanvas(f.editorToken, canvas); err != nil {
		t.Fatal(err)
	}
	operation := team.TeamTranscriptionRequest{OperationID: "video-operation", CanvasID: "video-canvas", CanvasRevision: 1, NodeID: "video-node", ResourceID: id}
	status, payload := f.call(t, "POST", "/api/team/canvases/video-canvas/transcriptions", f.editorToken, operation)
	transcriptionHTTPView(t, status, payload)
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
		status, payload = f.call(t, "GET", "/api/team/canvases/video-canvas/transcriptions/video-operation", f.editorToken, nil)
		view := transcriptionHTTPView(t, status, payload)
		if view.Status == model.TaskStatusSucceeded {
			if view.Result == nil || len(view.Result.Segments) != 1 || view.Result.Segments[0].Text != "视频字幕" || calls.Load() != 1 {
				t.Fatalf("video transcription result: %+v", view)
			}
			break
		}
		if view.Status == model.TaskStatusFailed {
			t.Fatalf("video transcription failed: %+v", view)
		}
		select {
		case <-timeout.C:
			t.Fatalf("video transcription timed out: %+v", view)
		case <-ticker.C:
		}
	}
}
