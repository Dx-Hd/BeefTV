package bootstrap

import (
	"bytes"
	"context"
	"crypto/rand"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	"infinite-canvas/backend/internal/beeftv"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/team"
	"infinite-canvas/backend/internal/workspace"
)

// The fixture only seeds a team, project, empty canvases and synthetic connection/rates.
// Characters, voice bindings, samples and graph edits must come from the product UI.
func TestTeamCharacterAudioBrowserIsolated(t *testing.T) {
	webDir, root := os.Getenv("TEAM_AUDIO_WEB_BUILD"), os.Getenv("TEAM_AUDIO_RUN_DIR")
	if webDir == "" || root == "" {
		t.Skip("run web/test/team-character-audio-isolated-runner.mjs")
	}
	root, err := filepath.EvalSymlinks(root)
	if err != nil {
		t.Fatal(err)
	}
	dataDir := t.TempDir()
	for _, path := range []string{dataDir, webDir} {
		actual, err := filepath.EvalSymlinks(path)
		if err != nil {
			t.Fatal(err)
		}
		rel, err := filepath.Rel(root, actual)
		if err != nil || rel == "." || rel == ".." || strings.HasPrefix(rel, ".."+string(filepath.Separator)) || filepath.IsAbs(rel) {
			t.Fatal("fixture path outside isolated run")
		}
	}
	audio, err := os.ReadFile(filepath.Join("..", "app", "testdata", "managed-audio-fixture.mp3"))
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
	capability := beeftv.MediaCapability{Operations: []string{"synthesize"}, Options: []string{"voice", "speed", "pitch", "volume"}, ReferenceKinds: []string{"audio"}, MaxOutputs: 1}
	var mu sync.Mutex
	var requests []beeftv.MediaRequest
	var bodies [][]byte
	var keys []string
	var uploads int
	var ticket beeftv.UploadRequest
	var uploaded []byte
	gates := []chan struct{}{make(chan struct{}), make(chan struct{})}
	once := []*sync.Once{{}, {}}
	release := func(i int) { once[i].Do(func() { close(gates[i]) }) }
	var upstream *httptest.Server
	upstream = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		origin := upstream.URL
		result := func(ref string) {
			_ = json.NewEncoder(w).Encode(map[string]any{"task_ref": ref, "media_type": "audio", "status": "completed", "outputs": []any{map[string]any{"kind": "audio", "url": origin + "/result.mp3"}}, "billing_state": "settled", "usage_state": "completed"})
		}
		switch {
		case r.URL.Path == "/api/oauth/device/code":
			_ = json.NewEncoder(w).Encode(map[string]any{"device_code": "fixture", "user_code": "ABCD-EFGH", "verification_uri": origin + "/desktop-auth", "expires_in": 60, "interval": 1})
		case r.URL.Path == "/api/oauth/device/token":
			_ = json.NewEncoder(w).Encode(map[string]any{"api_key": "fixture-key", "base_url": origin + "/v1", "token_id": 101, "market": "enterprise", "group": "enterprise", "account": map[string]any{"id": 7, "username": "fixture"}})
		case r.URL.Path == "/api/oauth/device/complete":
			_ = json.NewEncoder(w).Encode(map[string]any{"success": true})
		case r.URL.Path == "/v1/beeftv/connection":
			_ = json.NewEncoder(w).Encode(map[string]any{"market": "enterprise", "token_id": 101, "account": map[string]any{"id": 7, "username": "fixture"}})
		case r.URL.Path == "/api/enterprise/catalog":
			http.NotFound(w, r)
		case r.URL.Path == "/v1/models":
			w.Header().Set(beeftv.MediaProtocolHeader, beeftv.MediaProtocolVersion)
			_ = json.NewEncoder(w).Encode(map[string]any{"media_protocol": beeftv.MediaDiscovery{Version: beeftv.MediaProtocolVersion, SupportedMediaTypes: []string{"audio"}, TaskSubmitURL: "/v1/media/tasks", TaskQueryURLTemplate: "/v1/media/tasks/{task_ref}", UploadsURL: "/v1/media/uploads"}, "data": []any{map[string]any{"id": "fixture-speech", "media_capabilities_version": "fixture-v1", "media_capabilities": map[string]any{"audio": capability}}}})
		case r.Method == http.MethodPost && r.URL.Path == "/v1/media/uploads":
			mu.Lock()
			uploads++
			err := json.NewDecoder(r.Body).Decode(&ticket)
			mu.Unlock()
			if err != nil {
				t.Error(err)
			}
			_ = json.NewEncoder(w).Encode(beeftv.UploadSession{Ticket: "ticket", UploadURL: origin + "/upload", UploadMethod: "PUT"})
		case r.Method == http.MethodPut && r.URL.Path == "/upload":
			data, err := io.ReadAll(io.LimitReader(r.Body, 4<<20))
			if err != nil {
				t.Error(err)
			}
			mu.Lock()
			uploaded = data
			mu.Unlock()
		case r.Method == http.MethodPost && r.URL.Path == "/v1/media/uploads/complete":
			mu.Lock()
			item, data := ticket, append([]byte(nil), uploaded...)
			mu.Unlock()
			digest := sha256.Sum256(data)
			if item.Bytes != int64(len(data)) || item.SHA256 != hex.EncodeToString(digest[:]) || !bytes.Equal(data, audio) {
				t.Error("sample upload differs from browser fixture bytes")
			}
			_ = json.NewEncoder(w).Encode(beeftv.UploadedMedia{URL: origin + "/reference.mp3", Kind: item.Kind, Mime: item.Mime, Bytes: item.Bytes, SHA256: item.SHA256})
		case r.Method == http.MethodPost && r.URL.Path == "/v1/media/tasks":
			body, err := io.ReadAll(io.LimitReader(r.Body, 4<<20))
			if err != nil {
				t.Error(err)
			}
			var request beeftv.MediaRequest
			if err := json.Unmarshal(body, &request); err != nil {
				t.Error(err)
			}
			mu.Lock()
			index := len(requests)
			requests = append(requests, request)
			bodies = append(bodies, body)
			keys = append(keys, r.Header.Get("Idempotency-Key"))
			mu.Unlock()
			if index >= len(gates) {
				t.Error("duplicate upstream send")
				w.WriteHeader(500)
				return
			}
			select {
			case <-gates[index]:
			case <-r.Context().Done():
				return
			}
			result(request.TaskRef)
		case r.Method == http.MethodGet && strings.HasPrefix(r.URL.Path, "/v1/media/tasks/"):
			mu.Lock()
			index := -1
			ref := strings.TrimPrefix(r.URL.Path, "/v1/media/tasks/")
			for i, request := range requests {
				if request.TaskRef == ref {
					index = i
				}
			}
			mu.Unlock()
			if index < 0 {
				http.NotFound(w, r)
				return
			}
			select {
			case <-gates[index]:
			case <-r.Context().Done():
				return
			}
			result(ref)
		case r.URL.Path == "/result.mp3":
			w.Header().Set("Content-Type", "audio/mpeg")
			_, _ = w.Write(audio)
		default:
			t.Errorf("unexpected synthetic upstream: %s %s", r.Method, r.URL.Path)
			http.NotFound(w, r)
		}
	}))
	t.Cleanup(upstream.Close)
	t.Cleanup(func() { release(0); release(1) })
	t.Setenv(beeftv.TestOriginEnv, upstream.URL)
	rt, err := Open(context.Background(), Config{DataDir: dataDir, ListenAddr: "127.0.0.1:0", TeamListenAddr: "127.0.0.1:0", TeamWebDir: webDir, AutoMigrate: true, ShutdownTimeout: 5 * time.Second})
	if err != nil {
		t.Fatal(err)
	}
	rt.personalChild = true
	t.Cleanup(func() { release(0); release(1); _ = rt.Close(context.Background()) })
	provider, err := workspace.NewProviderConfig(dataDir)
	if err != nil {
		t.Fatal(err)
	}
	connection, err := beeftv.New(beeftv.Options{DataDir: dataDir, Origin: upstream.URL, Provider: provider, HTTPClient: upstream.Client(), OpenURL: func(string) error { return nil }, Sleep: func(time.Duration) {}, FetchCatalog: func(string, string) ([]beeftv.CatalogModel, error) {
		return []beeftv.CatalogModel{{ID: "fixture-speech", MediaCapabilitiesVersion: "fixture-v1", MediaCapabilities: map[string]beeftv.MediaCapability{"audio": capability}}}, nil
	}})
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(connection.Close)
	if _, err := connection.Start(context.Background()); err != nil {
		t.Fatal(err)
	}
	deadline := time.Now().Add(5 * time.Second)
	for connection.Status().State != beeftv.StateConnected && time.Now().Before(deadline) {
		time.Sleep(10 * time.Millisecond)
	}
	if connection.Status().State != beeftv.StateConnected {
		t.Fatal("synthetic OAuth did not connect")
	}
	rt.service.SetBeefTV(connection)
	owner, err := rt.service.LocalWorkspaceOwner()
	if err != nil {
		t.Fatal(err)
	}
	teams := team.New(rt.db)
	principal := team.Principal{WorkspaceID: owner.ID}
	group, err := teams.Create(owner.ID, "角色配音验收团队")
	if err != nil {
		t.Fatal(err)
	}
	_, invite, err := teams.Invite(group.ID, principal, team.RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, token, err := teams.Join(invite, "audio-editor", "角色编辑", "fixture-password")
	if err != nil {
		t.Fatal(err)
	}
	if _, _, err := teams.GrantPoints(group.ID, principal, "fixture-fund", 100, ""); err != nil {
		t.Fatal(err)
	}
	rates := []points.AudioRate{
		{ModelKey: "beeftv::fixture-speech", Voice: "alloy", Format: "mp3", PointsPerThousand: 1000},
		{ModelKey: "beeftv::fixture-speech", Voice: "auto", Format: "mp3", PointsPerThousand: 1000, AdvancedRates: []points.AudioAdvancedRate{{AudioSpeed: "1", AudioPitch: "0", AudioVolume: "1", ReferenceAudios: 1, PointsPerThousand: 2000}}},
	}
	if _, err := points.New(rt.db).SaveAudioRates(0, rates, owner.ID); err != nil {
		t.Fatal(err)
	}
	workbench := team.NewCanvasWorkspace(rt.db, rt.service.CanvasService(), rt.service.ResourceService(), rt.service)
	project, err := workbench.CreateProject(token, "角色配音验收项目")
	if err != nil {
		t.Fatal(err)
	}
	for _, id := range []string{"audio-voice", "audio-sample"} {
		body, _ := json.Marshal(map[string]any{"id": id, "title": id, "revision": 0, "nodes": []any{}, "connections": []any{}})
		saved, err := workbench.CreateCanvas(token, body)
		if err != nil {
			t.Fatal(err)
		}
		if _, err := workbench.AssignCanvasProject(token, id, project.ID, saved.Revision); err != nil {
			t.Fatal(err)
		}
	}
	var characterCount int64
	if err := rt.db.Model(&model.Asset{}).Where("user_id = ? AND category = ?", group.ID, model.AssetCategoryCharacter).Count(&characterCount).Error; err != nil || characterCount != 0 {
		t.Fatal("fixture must not seed characters")
	}
	key := make([]byte, 16)
	if _, err := rand.Read(key); err != nil {
		t.Fatal(err)
	}
	fixtureKey := hex.EncodeToString(key)
	realHandler := rt.teamHandler
	rt.teamHandler = http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if !strings.HasPrefix(r.URL.Path, "/__character_audio_fixture__/") {
			realHandler.ServeHTTP(w, r)
			return
		}
		if r.Header.Get("X-Character-Audio-Fixture") != fixtureKey {
			w.WriteHeader(http.StatusForbidden)
			return
		}
		switch {
		case r.Method == http.MethodGet && r.URL.Path == "/__character_audio_fixture__/snapshot":
			var charges []model.TeamGenerationCharge
			var account model.TeamPointAccount
			var reserves int64
			if rt.db.Where("team_id = ?", group.ID).Order("created_at").Find(&charges).Error != nil || rt.db.First(&account, "team_id = ?", group.ID).Error != nil || rt.db.Model(&model.TeamPointEvent{}).Where("team_id = ? AND kind = ?", group.ID, "reserve").Count(&reserves).Error != nil {
				w.WriteHeader(500)
				return
			}
			mu.Lock()
			defer mu.Unlock()
			_ = json.NewEncoder(w).Encode(map[string]any{"charges": charges, "balance": account.Balance, "reserves": reserves, "requests": requests, "uploads": uploads})
		case r.Method == http.MethodPost && r.URL.Path == "/__character_audio_fixture__/release-voice":
			release(0)
			w.WriteHeader(204)
		case r.Method == http.MethodPost && r.URL.Path == "/__character_audio_fixture__/release-sample":
			release(1)
			w.WriteHeader(204)
		default:
			w.WriteHeader(404)
		}
	})
	if err := rt.Start(); err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 6*time.Minute)
	defer cancel()
	script, err := filepath.Abs(filepath.Join("..", "..", "..", "web", "test", "team-character-audio-real.browser.test.mjs"))
	if err != nil {
		t.Fatal(err)
	}
	command := exec.CommandContext(ctx, "node", "--test", script)
	command.Dir = filepath.Dir(filepath.Dir(script))
	command.Env = append(os.Environ(), "TEAM_AUDIO_ORIGIN=http://"+rt.teamListener.Addr().String(), "TEAM_AUDIO_TEAM="+group.ID, "TEAM_AUDIO_FIXTURE_KEY="+fixtureKey)
	output, err := command.CombinedOutput()
	if err != nil {
		t.Fatalf("real audio browser failed: %v\n%s", err, output)
	}
	t.Log(string(output))
	var charges []model.TeamGenerationCharge
	if err := rt.db.Where("team_id = ?", group.ID).Order("created_at").Find(&charges).Error; err != nil || len(charges) != 2 {
		t.Fatalf("expected two charges: %d %v", len(charges), err)
	}
	for i, charge := range charges {
		expected := int64(6 * (i + 1))
		if charge.Status != "settled" || charge.Points != expected || len(charge.MediaCharacterProofHash) != 64 {
			t.Fatalf("invalid settled character charge: %s %d", charge.Status, charge.Points)
		}
		var task model.Task
		if err := rt.db.First(&task, "id = ?", charge.TaskID).Error; err != nil || task.Status != model.TaskStatusSucceeded {
			t.Fatalf("worker failed: %v %s %s", err, task.Status, task.Error)
		}
		var canvas model.CanvasProject
		if err := rt.db.First(&canvas, "id = ? AND user_id = ?", charge.CanvasID, group.ID).Error; err != nil {
			t.Fatal(err)
		}
		var doc struct {
			Nodes []struct {
				ID       string         `json:"id"`
				Type     string         `json:"type"`
				Metadata map[string]any `json:"metadata"`
			} `json:"nodes"`
		}
		if err := json.Unmarshal([]byte(canvas.PayloadJSON), &doc); err != nil {
			t.Fatal(err)
		}
		bound := false
		for _, node := range doc.Nodes {
			if node.ID != charge.NodeID {
				continue
			}
			key, _ := node.Metadata["storageKey"].(string)
			if node.Type != "audio" || node.Metadata["taskId"] != task.ID || node.Metadata["taskStatus"] != "succeeded" || !strings.HasPrefix(key, "resource:") {
				t.Fatal("audio node missing durable worker binding")
			}
			var resource model.Resource
			if err := rt.db.First(&resource, "id = ? AND user_id = ? AND kind = ? AND status = ?", strings.TrimPrefix(key, "resource:"), group.ID, "audio", model.ResourceStatusReady).Error; err != nil {
				t.Fatal(err)
			}
			bound = true
		}
		if !bound {
			t.Fatal("output target missing")
		}
	}
	mu.Lock()
	defer mu.Unlock()
	if len(requests) != 2 || uploads != 1 || !bytes.Equal(uploaded, audio) {
		t.Fatalf("wire count/bytes mismatch: sends=%d uploads=%d", len(requests), uploads)
	}
	for i, request := range requests {
		if request.Operation != "synthesize" || request.Input.Prompt != "风从远处来。" || len(request.Input.References) != i || keys[i] == "" || bytes.Contains(bodies[i], []byte("sample:")) {
			t.Fatal("wire did not preserve plain text / audio reference / idempotency")
		}
	}
	if requests[0].Options["voice"] != "alloy" {
		t.Fatal("selected real voice not sent")
	}
	if _, exists := requests[1].Options["voice"]; exists {
		t.Fatal("sample placeholder sent as voice")
	}
	t.Log("verified UI-created roles, alloy voice, exact sample bytes, two real workers, 6+12 points, one reserve per task, durable audio results")
}
