package handler

import (
	"context"
	"encoding/json"
	"io"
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
)

func TestTeamTranscriptionIsolatedBrowser(t *testing.T) {
	if os.Getenv("RUN_TEAM_TRANSCRIPTION_BROWSER") != "1" {
		t.Skip("set RUN_TEAM_TRANSCRIPTION_BROWSER=1 to run the isolated browser fixture")
	}
	var calls atomic.Int32
	permits := make(chan struct{}, 8)
	whisper := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodPost || r.URL.Path != "/inference" || r.Header.Get("Authorization") != "" {
			http.Error(w, "unexpected", http.StatusBadRequest)
			return
		}
		calls.Add(1)
		select {
		case <-permits:
		case <-r.Context().Done():
			return
		}
		w.Header().Set("Content-Type", "application/json")
		_, _ = io.WriteString(w, `{"language":"zh","segments":[{"start":0.1,"end":0.9,"text":"测试字幕"}]}`)
	}))
	t.Cleanup(whisper.Close)
	t.Setenv("CANVAS_WHISPER_BASE_URL", whisper.URL)
	t.Setenv("CANVAS_FFMPEG_PATH", transcriptionTestFFmpeg(t))
	f := newTranscriptionHTTPFixture(t)
	f.createCanvas(t, "browser-canvas", "browser-node")
	other, err := f.members.Authenticate(f.otherToken)
	if err != nil {
		t.Fatal(err)
	}
	viewer, err := f.members.Authenticate(f.viewerToken)
	if err != nil {
		t.Fatal(err)
	}
	foreign, err := f.members.Authenticate(f.foreignToken)
	if err != nil {
		t.Fatal(err)
	}
	webDir, err := filepath.Abs(filepath.Join("..", "..", "..", "web"))
	if err != nil {
		t.Fatal(err)
	}
	bundle := filepath.Join(t.TempDir(), "transcription-fixture.js")
	build := exec.Command("bun", "run", "test/fixtures/team-transcription-build.ts", bundle)
	build.Dir = webDir
	if output, err := build.CombinedOutput(); err != nil {
		t.Fatalf("build isolated browser fixture: %v\n%s", err, output)
	}
	f.app.StartWorker()
	t.Cleanup(func() {
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		_ = f.app.StopWorker(ctx)
	})
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch {
		case r.URL.Path == "/__transcription_fixture":
			w.Header().Set("Content-Type", "application/json")
			_ = json.NewEncoder(w).Encode(map[string]any{
				"canvasId": "browser-canvas", "nodeId": "browser-node", "resourceId": f.resourceID,
				"editor":  map[string]any{"member": f.editor, "session": f.editorToken},
				"other":   map[string]any{"member": other, "session": f.otherToken},
				"viewer":  map[string]any{"member": viewer, "session": f.viewerToken},
				"foreign": map[string]any{"member": foreign, "session": f.foreignToken},
			})
		case r.URL.Path == "/__transcription_bundle.js":
			w.Header().Set("Content-Type", "text/javascript")
			http.ServeFile(w, r, bundle)
		case r.URL.Path == "/__control/state":
			var count, succeeded int64
			_ = f.db.Model(&model.Task{}).Count(&count).Error
			_ = f.db.Model(&model.Task{}).Where("status = ?", model.TaskStatusSucceeded).Count(&succeeded).Error
			_ = json.NewEncoder(w).Encode(map[string]any{"calls": calls.Load(), "tasks": count, "succeeded": succeeded})
		case r.URL.Path == "/__control/revoke-other" && r.Method == http.MethodPost:
			active := false
			if err := f.members.UpdateMember(f.teamID, other.ID, f.owner, "", &active); err != nil {
				http.Error(w, "fixture update failed", http.StatusInternalServerError)
				return
			}
			w.WriteHeader(http.StatusNoContent)
		case r.URL.Path == "/__control/release" && r.Method == http.MethodPost:
			permits <- struct{}{}
			w.WriteHeader(http.StatusNoContent)
		case r.URL.Path == "/__control/config" && r.Method == http.MethodPost:
			value := whisper.URL
			if r.URL.Query().Get("off") == "1" {
				value = ""
			}
			_ = os.Setenv("CANVAS_WHISPER_BASE_URL", value)
			w.WriteHeader(http.StatusNoContent)
		case r.URL.Path == "/api/timeline/transcriptions" && r.Method == http.MethodPost:
			_ = json.NewEncoder(w).Encode(map[string]any{"code": 0, "data": map[string]any{"id": "personal-fixture-task", "status": "queued"}, "msg": "ok"})
		case r.URL.Path == "/api/tasks/personal-fixture-task" && r.Method == http.MethodGet:
			_ = json.NewEncoder(w).Encode(map[string]any{"code": 0, "data": map[string]any{"id": "personal-fixture-task", "status": "succeeded", "resultJson": `{"segments":[{"startMs":0,"endMs":900,"text":"个人字幕"}]}`}, "msg": "ok"})
		case r.URL.Path == "/api/beeftv/connection/models" && r.Method == http.MethodPost:
			_ = json.NewEncoder(w).Encode(map[string]any{"code": 0, "data": map[string]any{"models": []any{map[string]any{"id": "fixture-cloud", "displayName": "fixture", "supportedEndpointTypes": []string{"audio.transcriptions"}}}}, "msg": "ok"})
		case strings.HasPrefix(r.URL.Path, "/api/team/"):
			f.server.Config.Handler.ServeHTTP(w, r)
		case r.URL.Path == "/parent":
			w.Header().Set("Content-Type", "text/html; charset=utf-8")
			src := "/frame?editor=1"
			if r.URL.Query().Get("dialog") == "1" {
				src += "&amp;dialog=1"
			}
			_, _ = io.WriteString(w, `<!doctype html><meta charset="utf-8"><iframe title="团队画布" src="`+src+`"></iframe>`)
		case r.URL.Path == "/frame":
			w.Header().Set("Content-Type", "text/html; charset=utf-8")
			_, _ = io.WriteString(w, `<!doctype html><meta charset="utf-8"><div id="root"></div><script type="module" src="/__transcription_bundle.js"></script>`)
		default:
			http.NotFound(w, r)
		}
	}))
	defer server.Close()
	ctx, cancel := context.WithTimeout(context.Background(), 3*time.Minute)
	defer cancel()
	command := exec.CommandContext(ctx, "node", "test/fixtures/team-transcription-browser-driver.mjs", server.URL)
	command.Dir = webDir
	if output, err := command.CombinedOutput(); err != nil {
		t.Fatalf("isolated browser: %v\n%s", err, output)
	}
	vite := exec.CommandContext(ctx, "node", "test/fixtures/team-transcription-vite-driver.mjs", server.URL, t.TempDir())
	vite.Dir = webDir
	if output, err := vite.CombinedOutput(); err != nil {
		t.Fatalf("isolated Vite browser: %v\n%s", err, output)
	}
	if calls.Load() != 6 {
		t.Fatalf("fake whisper calls = %d, want 6", calls.Load())
	}
}
