package bootstrap

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/team"
)

func TestTeamTextReferencesIsolatedBrowser(t *testing.T) {
	webDir := os.Getenv("TEAM_TEXT_REFERENCE_WEB_BUILD")
	root := os.Getenv("TEAM_TEXT_REFERENCE_RUN_DIR")
	if webDir == "" || root == "" {
		t.Skip("isolated browser build and run directory are required")
	}
	root, err := filepath.Abs(root)
	if err != nil {
		t.Fatal(err)
	}
	dataDir := t.TempDir()
	if rel, err := filepath.Rel(root, dataDir); err != nil || rel == ".." || strings.HasPrefix(rel, ".."+string(filepath.Separator)) {
		t.Fatal("test temp directory is outside the isolated run directory")
	}
	if rel, err := filepath.Rel(root, webDir); err != nil || rel == ".." || strings.HasPrefix(rel, ".."+string(filepath.Separator)) {
		t.Fatal("test frontend build is outside the isolated run directory")
	}
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)

	var mu sync.Mutex
	var modelRequests []map[string]any
	cancelEntered := make(chan struct{})
	cancelRelease := make(chan struct{})
	scopeEntered := make(chan struct{})
	scopeRelease := make(chan struct{})
	var enteredOnce, releaseOnce, scopeEnteredOnce, scopeReleaseOnce sync.Once
	release := func() { releaseOnce.Do(func() { close(cancelRelease) }) }
	releaseScope := func() { scopeReleaseOnce.Do(func() { close(scopeRelease) }) }
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodPost || r.URL.Path != "/v1/chat/completions" {
			http.NotFound(w, r)
			return
		}
		var request map[string]any
		if json.NewDecoder(r.Body).Decode(&request) != nil {
			w.WriteHeader(http.StatusBadRequest)
			return
		}
		mu.Lock()
		modelRequests = append(modelRequests, request)
		mu.Unlock()
		encoded, _ := json.Marshal(request["messages"])
		if strings.Contains(string(encoded), "取消") {
			enteredOnce.Do(func() { close(cancelEntered) })
			select {
			case <-cancelRelease:
			case <-r.Context().Done():
				return
			}
		}
		if strings.Contains(string(encoded), "切换结果") {
			scopeEnteredOnce.Do(func() { close(scopeEntered) })
			select {
			case <-scopeRelease:
			case <-r.Context().Done():
				return
			}
		}
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{"choices":[{"message":{"content":"隔离模型生成的文字"}}]}`))
	}))
	t.Cleanup(upstream.Close)
	t.Cleanup(release)
	t.Cleanup(releaseScope)
	rt, err := Open(context.Background(), Config{DataDir: dataDir, ListenAddr: "127.0.0.1:0", TeamListenAddr: "127.0.0.1:0", TeamWebDir: webDir, AutoMigrate: true, ShutdownTimeout: 5 * time.Second})
	if err != nil {
		t.Fatal(err)
	}
	rt.personalChild = true
	t.Cleanup(func() { _ = rt.Close(context.Background()) })
	owner, err := rt.service.LocalWorkspaceOwner()
	if err != nil {
		t.Fatal(err)
	}
	teams := team.New(rt.db)
	principal := team.Principal{WorkspaceID: owner.ID}
	group, err := teams.Create(owner.ID, "引用验收团队")
	if err != nil {
		t.Fatal(err)
	}
	other, err := teams.Create(owner.ID, "另一验收团队")
	if err != nil {
		t.Fatal(err)
	}
	join := func(teamID, login, role string) string {
		t.Helper()
		_, invite, err := teams.Invite(teamID, principal, role, time.Now().Add(time.Hour))
		if err != nil {
			t.Fatal(err)
		}
		_, token, err := teams.Join(invite, login, login, "fixture-password")
		if err != nil {
			t.Fatal(err)
		}
		return token
	}
	editor := join(group.ID, "reference-editor", team.RoleEditor)
	join(group.ID, "reference-editor-two", team.RoleEditor)
	join(group.ID, "reference-viewer", team.RoleViewer)
	otherEditor := join(other.ID, "other-editor", team.RoleEditor)
	for _, teamID := range []string{group.ID, other.ID} {
		if _, _, err := teams.GrantPoints(teamID, principal, "fixture-fund", 100, ""); err != nil {
			t.Fatal(err)
		}
	}
	config, _ := json.Marshal(map[string]any{"textModel": "fixture::model", "channels": []any{map[string]any{
		"id": "fixture", "enabled": true, "baseUrl": upstream.URL + "/v1", "apiKey": "fixture-key", "apiFormat": "openai",
		"models": []string{"model"}, "modelProfiles": []any{map[string]any{"model": "model", "capability": "text", "protocol": "chat-completion"}},
	}}})
	if err := rt.service.SaveLocalModelConfig(config); err != nil {
		t.Fatal(err)
	}
	if _, err := points.New(rt.db).SaveTextRates(0, []points.TextRate{{ModelKey: "fixture::model", PointsPerCall: 7, MaxOutputTokens: 100}}, owner.ID); err != nil {
		t.Fatal(err)
	}
	workspace := team.NewCanvasWorkspace(rt.db, rt.service.CanvasService(), rt.service.ResourceService(), rt.service)
	for _, id := range []string{"text-asset", "changing-asset"} {
		asset, _ := json.Marshal(map[string]any{"id": id, "kind": "text", "title": id, "coverUrl": "", "tags": []string{}, "data": map[string]any{"content": "团队素材原文"}})
		if _, err := workspace.CreateAsset(editor, asset); err != nil {
			t.Fatal(err)
		}
	}
	for _, row := range []any{
		&model.Asset{ID: "text-character", UserID: group.ID, Kind: "entity", Category: model.AssetCategoryCharacter, Status: model.AssetVersionStatusConfirmed, PrimaryVersionID: "character-latest", Title: "阿甲"},
		&model.AssetVersion{ID: "character-previous", AssetID: "text-character", Version: 1, Status: model.AssetVersionStatusConfirmed, DefinitionJSON: `{"role":"旧设定"}`},
		&model.AssetVersion{ID: "character-latest", AssetID: "text-character", Version: 2, Status: model.AssetVersionStatusConfirmed, DefinitionJSON: `{"role":"当前设定"}`},
	} {
		if err := rt.db.Create(row).Error; err != nil {
			t.Fatal(err)
		}
	}
	createCanvas := func(token, id, title, prompt string, connected bool) {
		t.Helper()
		nodes := []any{map[string]any{"id": "target", "type": "text", "title": "文本生成", "position": map[string]int{"x": 500, "y": 100}, "width": 300, "height": 240, "metadata": map[string]any{"composerContent": prompt, "prompt": prompt, "model": "fixture::model"}}}
		connections := []any{}
		if connected {
			nodes = append(nodes, map[string]any{"id": "source", "type": "text", "title": "已保存文字", "position": map[string]int{"x": 80, "y": 100}, "width": 300, "height": 240, "metadata": map[string]any{"content": "连接节点原文"}})
			connections = append(connections, map[string]any{"id": "source-target", "fromNodeId": "source", "toNodeId": "target"})
		}
		document, _ := json.Marshal(map[string]any{"id": id, "title": title, "revision": 0, "nodes": nodes, "connections": connections})
		if _, err := workspace.CreateCanvas(token, document); err != nil {
			t.Fatal(err)
		}
	}
	createCanvas(editor, "reference-connected", "连接文字验收", "概括连接文字", true)
	createCanvas(editor, "reference-asset", "团队素材验收", "阅读 @[asset:text-asset]", false)
	createCanvas(editor, "reference-change", "引用变化验收", "阅读 @[asset:changing-asset]", false)
	createCanvas(editor, "reference-recover", "回执恢复验收", "恢复 @[asset:text-asset]", false)
	createCanvas(editor, "reference-cancel", "取消任务验收", "取消 @[asset:text-asset]", false)
	createCanvas(editor, "reference-scope", "切换作用域验收", "切换 @[asset:text-asset]", false)
	createCanvas(editor, "reference-scope-result", "结果切换验收", "切换结果 @[asset:text-asset]", false)
	createCanvas(otherEditor, "other-canvas", "另一团队画布", "另一团队的提示词", false)
	for _, item := range []struct{ id, title, policy string }{
		{"reference-character-current", "当前角色验收", "current"},
		{"reference-character-pinned", "固定角色验收", "pinned"},
	} {
		nodes := []any{
			map[string]any{"id": "person", "type": "text", "title": "阿甲", "position": map[string]int{"x": 80, "y": 100}, "width": 300, "height": 240, "metadata": map[string]any{"workflowKind": "character", "characterAssetId": "text-character", "characterVersionId": "character-latest", "characterVersionPolicy": item.policy, "characterName": "阿甲"}},
			map[string]any{"id": "target", "type": "text", "title": "文本生成", "position": map[string]int{"x": 500, "y": 100}, "width": 300, "height": 240, "metadata": map[string]any{"composerContent": "续写 @[node:person]", "prompt": "续写 @[node:person]", "model": "fixture::model"}},
		}
		document, _ := json.Marshal(map[string]any{"id": item.id, "title": item.title, "revision": 0, "nodes": nodes, "connections": []any{map[string]any{"id": "person-target", "fromNodeId": "person", "toNodeId": "target"}}})
		if _, err := workspace.CreateCanvas(editor, document); err != nil {
			t.Fatal(err)
		}
	}
	keyBytes := make([]byte, 16)
	if _, err := rand.Read(keyBytes); err != nil {
		t.Fatal(err)
	}
	fixtureKey := hex.EncodeToString(keyBytes)
	teamHandler := rt.teamHandler
	rt.teamHandler = http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if !strings.HasPrefix(r.URL.Path, "/__text_reference_fixture__/") {
			teamHandler.ServeHTTP(w, r)
			return
		}
		if r.Header.Get("X-Text-Reference-Fixture") != fixtureKey {
			w.WriteHeader(http.StatusForbidden)
			return
		}
		switch {
		case r.Method == http.MethodGet && r.URL.Path == "/__text_reference_fixture__/snapshot":
			var charges []model.TeamGenerationCharge
			var account model.TeamPointAccount
			if err := rt.db.Where("team_id = ?", group.ID).Order("created_at").Find(&charges).Error; err != nil {
				w.WriteHeader(http.StatusInternalServerError)
				return
			}
			if err := rt.db.First(&account, "team_id = ?", group.ID).Error; err != nil {
				w.WriteHeader(http.StatusInternalServerError)
				return
			}
			scopeState := ""
			for _, charge := range charges {
				if charge.CanvasID == "reference-scope-result" {
					var submission model.TeamTextSubmission
					if err := rt.db.First(&submission, "task_id = ?", charge.TaskID).Error; err == nil {
						scopeState = submission.State
					}
				}
			}
			mu.Lock()
			defer mu.Unlock()
			w.Header().Set("Content-Type", "application/json")
			_ = json.NewEncoder(w).Encode(map[string]any{"charges": charges, "balance": account.Balance, "modelRequests": modelRequests, "scopeSubmissionState": scopeState})
		case r.Method == http.MethodGet && r.URL.Path == "/__text_reference_fixture__/other-canvas":
			document, err := workspace.Canvas(otherEditor, "other-canvas")
			if err != nil {
				w.WriteHeader(http.StatusInternalServerError)
				return
			}
			w.Header().Set("Content-Type", "application/json")
			_, _ = w.Write(document)
		case r.Method == http.MethodGet && r.URL.Path == "/__text_reference_fixture__/await-scope-model":
			select {
			case <-scopeEntered:
				w.WriteHeader(http.StatusNoContent)
			case <-r.Context().Done():
			}
		case r.Method == http.MethodPost && r.URL.Path == "/__text_reference_fixture__/release-scope-model":
			releaseScope()
			w.WriteHeader(http.StatusNoContent)
		case r.Method == http.MethodGet && r.URL.Path == "/__text_reference_fixture__/await-cancel-model":
			select {
			case <-cancelEntered:
				w.WriteHeader(http.StatusNoContent)
			case <-r.Context().Done():
			}
		case r.Method == http.MethodPost && r.URL.Path == "/__text_reference_fixture__/release-cancel-model":
			release()
			w.WriteHeader(http.StatusNoContent)
		case r.Method == http.MethodPost && r.URL.Path == "/__text_reference_fixture__/change-asset":
			raw, err := workspace.Asset(editor, "changing-asset")
			var asset struct {
				TeamRevision string `json:"teamRevision"`
			}
			if err != nil || json.Unmarshal(raw, &asset) != nil {
				w.WriteHeader(http.StatusInternalServerError)
				return
			}
			content := "团队素材已被修改"
			if _, err := workspace.EditAsset(editor, "changing-asset", asset.TeamRevision, "changing-asset", &content); err != nil {
				w.WriteHeader(http.StatusInternalServerError)
				return
			}
			w.WriteHeader(http.StatusNoContent)
		case r.Method == http.MethodPost && r.URL.Path == "/__text_reference_fixture__/change-character-version":
			update := rt.db.Model(&model.Asset{}).Where("id = ? AND user_id = ?", "text-character", group.ID).UpdateColumn("primary_version_id", "character-previous")
			if update.Error != nil || update.RowsAffected != 1 {
				w.WriteHeader(http.StatusInternalServerError)
				return
			}
			w.WriteHeader(http.StatusNoContent)
		default:
			w.WriteHeader(http.StatusNotFound)
		}
	})
	if err := rt.Start(); err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 8*time.Minute)
	defer cancel()
	command := exec.CommandContext(ctx, "node", "--test", "test/team-text-references-real.browser.test.mjs")
	command.Dir = filepath.Join("..", "..", "..", "web")
	command.Env = append(os.Environ(), "TEAM_TEXT_REFERENCE_ORIGIN=http://"+rt.teamListener.Addr().String(), "TEAM_TEXT_REFERENCE_TEAM="+group.ID, "TEAM_TEXT_REFERENCE_OTHER_TEAM="+other.ID, "TEAM_TEXT_REFERENCE_FIXTURE_KEY="+fixtureKey)
	output, err := command.CombinedOutput()
	if err != nil {
		t.Fatalf("isolated browser failed: %v\n%s", err, output)
	}
	t.Log(fmt.Sprint(string(output)))
	personal := exec.CommandContext(ctx, "node", "--test", "test/personal-account.browser.test.mjs")
	personal.Dir = command.Dir
	personal.Env = append(os.Environ(), "PERSONAL_FIXTURE_URL=http://"+rt.teamListener.Addr().String())
	output, err = personal.CombinedOutput()
	if err != nil {
		t.Fatalf("isolated personal canvas browser failed: %v\n%s", err, output)
	}
	t.Log(string(output))
}
