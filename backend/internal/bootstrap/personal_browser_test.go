package bootstrap

import (
	"bytes"
	"context"
	"encoding/base64"
	"encoding/json"
	"fmt"
	"image"
	"image/color"
	"image/png"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"
)

func TestTeamUnifiedCanvasBrowser(t *testing.T) {
	webDir := os.Getenv("PERSONAL_WEB_BUILD")
	if webDir == "" {
		t.Skip("PERSONAL_WEB_BUILD is not set")
	}
	rt, err := Open(context.Background(), Config{DataDir: t.TempDir(), ListenAddr: "127.0.0.1:0", TeamListenAddr: "127.0.0.1:0", TeamWebDir: webDir, AutoMigrate: true, ShutdownTimeout: 5 * time.Second})
	if err != nil {
		t.Fatal(err)
	}
	rt.personalChild = true
	t.Cleanup(func() { _ = rt.Close(context.Background()) })
	if err := rt.Start(); err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 180*time.Second)
	defer cancel()
	command := exec.CommandContext(ctx, "node", "--test", "test/team-unified-live.browser.test.mjs")
	command.Dir = filepath.Join("..", "..", "..", "web")
	command.Env = append(os.Environ(), "TEAM_UNIFIED_REAL_URL=http://"+rt.teamListener.Addr().String())
	output, err := command.CombinedOutput()
	if err != nil {
		t.Fatalf("team canvas browser test: %v\n%s", err, output)
	}
	t.Log(string(output))
}

func TestPersonalAccountBrowser(t *testing.T) {
	webDir := os.Getenv("PERSONAL_WEB_BUILD")
	if webDir == "" {
		t.Skip("PERSONAL_WEB_BUILD is not set")
	}
	rt, err := Open(context.Background(), Config{DataDir: t.TempDir(), ListenAddr: "127.0.0.1:0", TeamListenAddr: "127.0.0.1:0", TeamWebDir: webDir, AutoMigrate: true, ShutdownTimeout: 5 * time.Second})
	if err != nil {
		t.Fatal(err)
	}
	rt.personalChild = true
	t.Cleanup(func() { _ = rt.Close(context.Background()) })
	if err := rt.Start(); err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 240*time.Second)
	defer cancel()
	origin := "http://" + rt.teamListener.Addr().String()
	for _, args := range [][]string{
		{"--test", "test/personal-account.browser.test.mjs"},
		{"--test", "--test-name-pattern=自助注册账号", "test/team-member-live.browser.test.mjs"},
	} {
		command := exec.CommandContext(ctx, "node", args...)
		command.Dir = filepath.Join("..", "..", "..", "web")
		command.Env = append(os.Environ(), "PERSONAL_FIXTURE_URL="+origin, "TEAM_ACCOUNT_FIXTURE_URL="+origin, "TEAM_ACCOUNT_CHROME=")
		output, err := command.CombinedOutput()
		if err != nil {
			t.Fatalf("account browser test: %v\n%s", err, output)
		}
		t.Log(string(output))
	}
}

func TestPersonalArtCritiqueBrowser(t *testing.T) {
	webDir := os.Getenv("PERSONAL_WEB_BUILD")
	if webDir == "" {
		t.Skip("PERSONAL_WEB_BUILD is not set")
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
	fixture, err := os.ReadFile(filepath.Join(repoRoot, "backend", "internal", "team", "art_critique_test_multi.json"))
	if err != nil {
		t.Fatal(err)
	}
	var stages struct {
		Responses map[string]json.RawMessage `json:"responses"`
	}
	if err := json.Unmarshal(fixture, &stages); err != nil {
		t.Fatal(err)
	}
	picture := image.NewNRGBA(image.Rect(0, 0, 2, 2))
	picture.SetNRGBA(0, 0, color.NRGBA{R: 255, A: 255})
	var encoded bytes.Buffer
	if err := png.Encode(&encoded, picture); err != nil {
		t.Fatal(err)
	}
	fixtureImage := base64.StdEncoding.EncodeToString(encoded.Bytes())
	type function struct {
		Name string `json:"name"`
	}
	var mu sync.Mutex
	calls := map[string]int{}
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		var request struct {
			Model    string `json:"model"`
			Messages []struct {
				Content json.RawMessage `json:"content"`
			} `json:"messages"`
			ToolChoice struct {
				Function function `json:"function"`
			} `json:"tool_choice"`
			Tools []struct {
				Function function `json:"function"`
			} `json:"tools"`
		}
		decodeErr := json.NewDecoder(r.Body).Decode(&request)
		stage := request.ToolChoice.Function.Name
		mu.Lock()
		calls[stage]++
		mu.Unlock()
		var images []string
		for _, message := range request.Messages {
			var parts []struct {
				Type     string `json:"type"`
				ImageURL struct {
					URL string `json:"url"`
				} `json:"image_url"`
			}
			if json.Unmarshal(message.Content, &parts) == nil {
				for _, part := range parts {
					if part.Type == "image_url" {
						images = append(images, part.ImageURL.URL)
					}
				}
			}
		}
		payload, knownStage := stages.Responses[stage]
		if decodeErr != nil || r.Method != http.MethodPost || r.URL.Path != "/v1/chat/completions" ||
			request.Model != "vision" || !knownStage || len(request.Tools) != 1 || request.Tools[0].Function.Name != stage ||
			len(images) != 1 || images[0] != "data:image/png;base64,"+fixtureImage {
			t.Errorf("unexpected synthetic model request: %s %s model=%q stage=%q images=%d decode=%v", r.Method, r.URL.Path, request.Model, stage, len(images), decodeErr)
			http.Error(w, "unexpected critique request", http.StatusBadRequest)
			return
		}
		w.Header().Set("Content-Type", "application/json")
		_, _ = fmt.Fprintf(w, `{"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":%q,"type":"function","function":{"name":%q,"arguments":%q}}]}}]}`, stage, stage, string(payload))
	}))
	t.Cleanup(upstream.Close)

	dataDir := t.TempDir()
	rt, err := Open(t.Context(), Config{Profile: ProfileDesktop, DataDir: dataDir, ListenAddr: "127.0.0.1:0", AutoMigrate: true, ShutdownTimeout: 5 * time.Second})
	if err != nil {
		t.Fatal(err)
	}
	// Disable unrelated background provider and plugin refreshes in this fixture.
	rt.personalChild = true
	t.Cleanup(func() { _ = rt.Close(context.Background()) })
	const capabilities = `{"version":1,"text":{"streaming":false,"references":{"maxImages":1,"maxImageBytes":10000}}}`
	config := fmt.Sprintf(`{"textModel":"fixture::vision","channels":[{"id":"fixture","scope":"user","name":"Synthetic vision","enabled":true,"baseUrl":%q,"apiKey":"synthetic-only","apiFormat":"openai","models":["vision"],"modelProfiles":[{"model":"vision","capability":"text","protocol":"chat-completion","capabilityConfig":%s}]}]}`, upstream.URL+"/v1", capabilities)
	if err := rt.service.SaveLocalModelConfig([]byte(config)); err != nil {
		t.Fatal(err)
	}
	api := rt.handler
	files := http.FileServer(http.Dir(webDir))
	rt.handler = http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch {
		case strings.HasPrefix(r.URL.Path, "/api/"):
			api.ServeHTTP(w, r)
		case r.URL.Path == "/plugins" || r.URL.Path == "/canvas/personal-critique-fixture":
			http.ServeFile(w, r, filepath.Join(webDir, "index.html"))
		default:
			files.ServeHTTP(w, r)
		}
	})
	if err := rt.Start(); err != nil {
		t.Fatal(err)
	}
	origin := strings.TrimSuffix(rt.BaseURL(), "/api")
	t.Logf("personal canvas=%s/canvas/personal-critique-fixture model=%s/v1/chat/completions web=%s SQLite data=%s", origin, upstream.URL, webDir, dataDir)
	ctx, cancel := context.WithTimeout(t.Context(), 140*time.Second)
	defer cancel()
	command := exec.CommandContext(ctx, "node", "--test", "--test-name-pattern=个人画布审美批改", filepath.Join(repoRoot, "web", "test", "personal-account.browser.test.mjs"))
	command.Dir = filepath.Join(repoRoot, "web")
	command.Env = append(os.Environ(),
		"PERSONAL_CRITIQUE_ORIGIN="+origin, "PERSONAL_CRITIQUE_PNG="+fixtureImage,
		"PERSONAL_CRITIQUE_LAUNCH_TOKEN="+rt.LaunchToken(), "PERSONAL_CRITIQUE_UI_TOKEN="+rt.UIBootstrapToken(),
	)
	output, err := command.CombinedOutput()
	mu.Lock()
	defer mu.Unlock()
	t.Logf("synthetic upstream calls=%v", calls)
	if err != nil {
		t.Fatalf("personal critique browser: %v\n%s", err, output)
	}
	t.Log(string(output))
	if len(stages.Responses) != 9 || len(calls) != 9 {
		t.Fatalf("expected nine distinct model stages, got %v", calls)
	}
	for stage := range stages.Responses {
		if calls[stage] != 1 {
			t.Errorf("stage %s called %d times", stage, calls[stage])
		}
	}
}
