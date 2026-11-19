package bootstrap

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"net/http/httputil"
	"net/url"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"infinite-canvas/backend/internal/model"
)

func TestPersonalAutoStoryboardBrowser(t *testing.T) {
	webDir := os.Getenv("PERSONAL_WEB_BUILD")
	var devFrontend *url.URL
	if origin := os.Getenv("PERSONAL_STORYBOARD_VITE_ORIGIN"); origin != "" {
		var err error
		devFrontend, err = url.Parse(origin)
		if err != nil || devFrontend.Scheme != "http" || devFrontend.Hostname() != "127.0.0.1" || devFrontend.Port() == "" || devFrontend.User != nil || devFrontend.RequestURI() != "/" {
			t.Fatal("storybook Vite fixture must be a plain HTTP loopback origin")
		}
	}
	if webDir == "" && devFrontend == nil {
		t.Skip("PERSONAL_WEB_BUILD or PERSONAL_STORYBOARD_VITE_ORIGIN is required")
	}
	repoRoot, err := filepath.Abs(filepath.Join("..", "..", ".."))
	if err != nil {
		t.Fatal(err)
	}
	const protocolPackage = "openai-chat-completions.beeftv-plugin"
	packages := t.TempDir()
	archive, err := os.ReadFile(filepath.Join(repoRoot, "plugin-packages", protocolPackage))
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(packages, protocolPackage), archive, 0600); err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", packages)
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")

	const canvasID = "personal-storyboard-fixture"
	const plot = "合成剧情：女孩在雨夜车站找到一封信。"
	const row = "女孩打开长椅上的信。"
	var calls atomic.Int32
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		calls.Add(1)
		var request struct {
			Model    string `json:"model"`
			Messages []struct {
				Role    string `json:"role"`
				Content string `json:"content"`
			} `json:"messages"`
		}
		err := json.NewDecoder(r.Body).Decode(&request)
		if err != nil || r.Method != http.MethodPost || r.URL.Path != "/v1/chat/completions" || request.Model != "story-text" {
			t.Errorf("unexpected synthetic storyboard request: %s %s model=%q decode=%v", r.Method, r.URL.Path, request.Model, err)
			http.Error(w, "unexpected storyboard request", http.StatusBadRequest)
			return
		}
		if len(request.Messages) == 0 || !strings.Contains(request.Messages[len(request.Messages)-1].Content, plot) {
			t.Error("synthetic provider did not receive the canvas plot")
		}
		content := fmt.Sprintf(`{"title":"雨夜来信","rows":[{"durationSeconds":5,"plotDescription":%q}]}`, row)
		w.Header().Set("Content-Type", "application/json")
		_, _ = fmt.Fprintf(w, `{"choices":[{"finish_reason":"stop","message":{"content":%q}}]}`, content)
	}))
	t.Cleanup(upstream.Close)

	rt, err := Open(t.Context(), Config{Profile: ProfileDesktop, DataDir: t.TempDir(), ListenAddr: "127.0.0.1:0", AutoMigrate: true, ShutdownTimeout: 5 * time.Second})
	if err != nil {
		t.Fatal(err)
	}
	// Keep this desktop fixture limited to its synthetic model and local API.
	rt.personalChild = true
	t.Cleanup(func() { _ = rt.Close(context.Background()) })
	const capabilities = `{"version":1,"text":{"streaming":false}}`
	config := fmt.Sprintf(`{"textModel":"fixture::story-text","channels":[{"id":"fixture","scope":"user","name":"Synthetic storyboard","enabled":true,"baseUrl":%q,"apiKey":"synthetic-only","apiFormat":"openai","models":["story-text"],"modelProfiles":[{"model":"story-text","capability":"text","protocol":"chat-completion","capabilityConfig":%s}]}]}`, upstream.URL+"/v1", capabilities)
	if err := rt.service.SaveLocalModelConfig([]byte(config)); err != nil {
		t.Fatal(err)
	}
	api := rt.handler
	files := http.FileServer(http.Dir(webDir))
	var frontend http.Handler = http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path == "/canvas/"+canvasID {
			http.ServeFile(w, r, filepath.Join(webDir, "index.html"))
			return
		}
		files.ServeHTTP(w, r)
	})
	if devFrontend != nil {
		frontend = &httputil.ReverseProxy{Rewrite: func(req *httputil.ProxyRequest) { req.SetURL(devFrontend) }}
	}
	rt.handler = http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if strings.HasPrefix(r.URL.Path, "/api/") {
			api.ServeHTTP(w, r)
			return
		}
		frontend.ServeHTTP(w, r)
	})
	if err := rt.Start(); err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithTimeout(t.Context(), 120*time.Second)
	defer cancel()
	command := exec.CommandContext(ctx, "node", "--test", "--test-name-pattern=临时 SQLite", filepath.Join(repoRoot, "web", "test", "personal-auto-storyboard.browser.test.mjs"))
	command.Dir = filepath.Join(repoRoot, "web")
	command.Env = append(os.Environ(),
		"PERSONAL_STORYBOARD_ORIGIN="+strings.TrimSuffix(rt.BaseURL(), "/api"),
		"PERSONAL_STORYBOARD_LAUNCH_TOKEN="+rt.LaunchToken(), "PERSONAL_STORYBOARD_UI_TOKEN="+rt.UIBootstrapToken(),
	)
	output, err := command.CombinedOutput()
	if err != nil {
		t.Fatalf("personal storyboard browser: %v (provider calls=%d)\n%s", err, calls.Load(), output)
	}
	t.Log(string(output))
	var tasks []model.Task
	if err := rt.db.Where("project_id = ? AND type = ? AND operation = ?", canvasID, "canvas_text", "storyboard").Find(&tasks).Error; err != nil {
		t.Fatal(err)
	}
	if calls.Load() != 1 || len(tasks) != 1 || tasks[0].Status != model.TaskStatusSucceeded || !strings.Contains(tasks[0].ResultJSON, row) {
		t.Fatalf("expected one successful persisted storyboard task and one upstream call, got tasks=%d calls=%d", len(tasks), calls.Load())
	}
}
