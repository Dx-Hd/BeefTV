package bootstrap

import (
	"bytes"
	"context"
	"crypto/rand"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"errors"
	"image"
	"image/color"
	"image/png"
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

	cw "infinite-canvas/backend/internal/canvasworkflow"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/team"
)

type mixedBrowserCatalog struct{}

func (mixedBrowserCatalog) ModelCatalog(_, _ string) (team.ModelCatalog, error) {
	return team.ModelCatalog{Models: []team.CatalogModel{{ModelKey: "fixture::image", DisplayName: "测试图片", Capability: "image"}}}, nil
}

func TestTeamWorkflowMixedBrowserIsolated(t *testing.T) {
	webDir, root := os.Getenv("TEAM_WORKFLOW_MIXED_WEB_BUILD"), os.Getenv("TEAM_WORKFLOW_MIXED_RUN_DIR")
	if webDir == "" || root == "" {
		t.Skip("isolated workflow browser build and run directory are required")
	}
	root, err := filepath.Abs(root)
	if err != nil {
		t.Fatal(err)
	}
	dataDir := t.TempDir()
	for _, path := range []string{dataDir, webDir} {
		absolute, err := filepath.Abs(path)
		if err != nil {
			t.Fatal(err)
		}
		relative, err := filepath.Rel(root, absolute)
		if err != nil || relative == "." || relative == ".." || strings.HasPrefix(relative, ".."+string(filepath.Separator)) {
			t.Fatal("test data or frontend build is outside the isolated run directory")
		}
	}
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
	picture := func(shade color.RGBA) []byte {
		img := image.NewRGBA(image.Rect(0, 0, 2, 2))
		img.SetRGBA(0, 0, shade)
		var encoded bytes.Buffer
		if err := png.Encode(&encoded, img); err != nil {
			t.Fatal(err)
		}
		return encoded.Bytes()
	}
	first, independent := picture(color.RGBA{R: 255, A: 255}), picture(color.RGBA{B: 255, A: 255})
	type captured struct {
		Prompt string   `json:"prompt"`
		Images [][]byte `json:"images"`
		Error  string   `json:"error,omitempty"`
	}
	var mu sync.Mutex
	requests := []captured{}
	gate := make(chan struct{})
	var releaseOnce sync.Once
	release := func() { releaseOnce.Do(func() { close(gate) }) }
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		entry := captured{}
		switch r.URL.Path {
		case "/v1/images/generations":
			var body map[string]any
			if err := json.NewDecoder(r.Body).Decode(&body); err != nil {
				entry.Error = err.Error()
			}
			entry.Prompt, _ = body["prompt"].(string)
		case "/v1/images/edits":
			reader, err := r.MultipartReader()
			if err != nil {
				entry.Error = err.Error()
				break
			}
			for {
				part, err := reader.NextPart()
				if errors.Is(err, io.EOF) {
					break
				}
				if err != nil {
					entry.Error = err.Error()
					break
				}
				data, err := io.ReadAll(io.LimitReader(part, 4<<20))
				if err != nil {
					entry.Error = err.Error()
					break
				}
				switch part.FormName() {
				case "prompt":
					entry.Prompt = string(data)
				case "image":
					entry.Images = append(entry.Images, data)
				}
			}
		default:
			entry.Error = "unexpected synthetic upstream path"
		}
		mu.Lock()
		requests = append(requests, entry)
		mu.Unlock()
		if entry.Error != "" {
			w.WriteHeader(http.StatusBadRequest)
			return
		}
		if entry.Prompt == "描绘 灯下的红伞" {
			select {
			case <-gate:
			case <-r.Context().Done():
				return
			}
		}
		output := first
		if entry.Prompt == "独立生成" {
			output = independent
		}
		w.Header().Set("Content-Type", "application/json")
		_ = json.NewEncoder(w).Encode(map[string]any{"data": []map[string]string{{"b64_json": base64.StdEncoding.EncodeToString(output)}}})
	}))
	t.Cleanup(upstream.Close)
	t.Cleanup(release)
	rt, err := Open(context.Background(), Config{DataDir: dataDir, ListenAddr: "127.0.0.1:0", TeamListenAddr: "127.0.0.1:0", TeamWebDir: webDir, AutoMigrate: true, ShutdownTimeout: 5 * time.Second})
	if err != nil {
		t.Fatal(err)
	}
	rt.personalChild = true
	t.Cleanup(func() { release(); _ = rt.Close(context.Background()) })
	owner, err := rt.service.LocalWorkspaceOwner()
	if err != nil {
		t.Fatal(err)
	}
	teams := team.New(rt.db)
	principal := team.Principal{WorkspaceID: owner.ID}
	group, err := teams.Create(owner.ID, "工作流验收团队")
	if err != nil {
		t.Fatal(err)
	}
	_, invitation, err := teams.Invite(group.ID, principal, team.RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, token, err := teams.Join(invitation, "workflow-editor", "工作流编辑", "fixture-password")
	if err != nil {
		t.Fatal(err)
	}
	if _, _, err := teams.GrantPoints(group.ID, principal, "fixture-fund", 100, ""); err != nil {
		t.Fatal(err)
	}
	config, _ := json.Marshal(map[string]any{"imageModel": "fixture::image", "channels": []any{map[string]any{"id": "fixture", "enabled": true, "baseUrl": upstream.URL + "/v1", "apiKey": "fixture-only", "models": []string{"image"}, "modelProfiles": []any{map[string]any{"model": "image", "capability": "image", "protocol": "openai-image"}}}}})
	if err := rt.service.SaveLocalModelConfig(config); err != nil {
		t.Fatal(err)
	}
	if _, err := points.New(rt.db).SaveImageRates(0, []points.ImageRate{{ModelKey: "fixture::image", Size: "1024x1024", Quality: "standard", PointsPerImage: 8, AllowReferenceImage: true, ReferenceRates: []points.ImageReferenceRate{{ReferenceImages: 2, PointsPerImage: 12}}}}, owner.ID); err != nil {
		t.Fatal(err)
	}
	workspace := team.NewCanvasWorkspace(rt.db, rt.service.CanvasService(), rt.service.ResourceService(), rt.service)
	imageNode := func(id, prompt string) cw.Node {
		return cw.Node{ID: id, Title: id, Role: "operation", MediaType: "image", OperationID: "generate.image", OperationVersion: 1, Config: map[string]any{"modelOption": "fixture::image", "prompt": prompt, "size": "1024x1024", "quality": "standard"}}
	}
	definition := cw.Definition{Version: 1, PresentationVersion: 1, Nodes: []cw.Node{{ID: "words", Title: "文本输入", Role: "input", MediaType: "text"}, imageNode("first", "描绘 @[node:words]"), imageNode("independent", "独立生成"), imageNode("final", "融合两张参考图")}, Edges: []cw.Edge{{From: "words", To: "first", FromPort: "output", ToPort: "prompt"}, {From: "first", To: "final", FromPort: "output", ToPort: "referenceImages", Order: 1}, {From: "independent", To: "final", FromPort: "output", ToPort: "referenceImages", Order: 0}}, OutputNodeIDs: []string{"final"}}
	template, err := workspace.CreateWorkflow(token, cw.CreateRequest{Name: "文本多步工作流", Definition: definition}, mixedBrowserCatalog{})
	if err != nil {
		t.Fatal(err)
	}
	nodes := []any{
		map[string]any{"id": "frame", "type": "reusable-workflow", "title": "工作流", "position": map[string]int{"x": 40, "y": 80}, "width": 900, "height": 900},
		map[string]any{"id": "instance", "type": "workflow-control", "title": "文本多步工作流", "parentId": "frame", "position": map[string]int{"x": 80, "y": 130}, "width": 680, "height": 180, "metadata": map[string]any{"reusableWorkflow": map[string]any{"layoutVersion": 1, "templateId": template.ID, "templateRevision": template.Revision, "definition": template.Definition}}},
		map[string]any{"id": "slot-words", "type": "text", "title": "文本输入", "parentId": "frame", "position": map[string]int{"x": 80, "y": 380}, "width": 220, "height": 180, "metadata": map[string]any{"content": "灯下的红伞", "workflowSlot": map[string]any{"instanceId": "instance", "nodeId": "words", "role": "input", "mediaType": "text"}}},
	}
	for index, id := range []string{"first", "independent", "final"} {
		nodes = append(nodes, map[string]any{"id": "slot-" + id, "type": "image", "title": id, "parentId": "frame", "position": map[string]int{"x": 330 + index*220, "y": 380}, "width": 200, "height": 180, "metadata": map[string]any{"workflowSlot": map[string]any{"instanceId": "instance", "nodeId": id, "role": "operation", "mediaType": "image"}}})
	}
	doc, _ := json.Marshal(map[string]any{"id": "workflow-mixed", "title": "文本多步画布", "revision": 0, "nodes": nodes, "connections": []any{map[string]any{"id": "text-first", "fromNodeId": "slot-words", "toNodeId": "slot-first"}, map[string]any{"id": "first-final", "fromNodeId": "slot-first", "toNodeId": "slot-final"}, map[string]any{"id": "independent-final", "fromNodeId": "slot-independent", "toNodeId": "slot-final"}}})
	if _, err := workspace.CreateCanvas(token, doc); err != nil {
		t.Fatal(err)
	}
	key := make([]byte, 16)
	if _, err := rand.Read(key); err != nil {
		t.Fatal(err)
	}
	fixtureKey := hex.EncodeToString(key)
	teamHandler := rt.teamHandler
	rt.teamHandler = http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if !strings.HasPrefix(r.URL.Path, "/__mixed_workflow_fixture__/") {
			teamHandler.ServeHTTP(w, r)
			return
		}
		if r.Header.Get("X-Mixed-Workflow-Fixture") != fixtureKey {
			w.WriteHeader(http.StatusForbidden)
			return
		}
		switch {
		case r.Method == http.MethodGet && r.URL.Path == "/__mixed_workflow_fixture__/snapshot":
			var charges []model.TeamGenerationCharge
			var account model.TeamPointAccount
			if rt.db.Where("team_id = ?", group.ID).Order("created_at").Find(&charges).Error != nil || rt.db.First(&account, "team_id = ?", group.ID).Error != nil {
				w.WriteHeader(http.StatusInternalServerError)
				return
			}
			mu.Lock()
			defer mu.Unlock()
			w.Header().Set("Content-Type", "application/json")
			_ = json.NewEncoder(w).Encode(map[string]any{"charges": charges, "balance": account.Balance, "requests": requests})
		case r.Method == http.MethodPost && r.URL.Path == "/__mixed_workflow_fixture__/release":
			release()
			w.WriteHeader(http.StatusNoContent)
		default:
			w.WriteHeader(http.StatusNotFound)
		}
	})
	if err := rt.Start(); err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Minute)
	defer cancel()
	command := exec.CommandContext(ctx, "node", "--test", "test/team-workflow-mixed-real.browser.test.mjs")
	command.Dir = filepath.Join("..", "..", "..", "web")
	for _, name := range []string{"PATH", "Path", "SystemRoot", "SYSTEMROOT", "WINDIR", "COMSPEC", "PATHEXT", "USERPROFILE", "LOCALAPPDATA", "APPDATA", "HOMEDRIVE", "HOMEPATH", "TEMP", "TMP", "TMPDIR"} {
		if value, ok := os.LookupEnv(name); ok {
			command.Env = append(command.Env, name+"="+value)
		}
	}
	command.Env = append(command.Env, "TEAM_WORKFLOW_MIXED_ORIGIN=http://"+rt.teamListener.Addr().String(), "TEAM_WORKFLOW_MIXED_TEAM="+group.ID, "TEAM_WORKFLOW_MIXED_FIXTURE_KEY="+fixtureKey)
	output, err := command.CombinedOutput()
	if err != nil {
		t.Fatalf("isolated workflow browser failed: %v\n%s", err, output)
	}
	t.Log(string(output))
	var charges []model.TeamGenerationCharge
	if err := rt.db.Where("team_id = ?", group.ID).Order("created_at").Find(&charges).Error; err != nil || len(charges) != 3 {
		t.Fatalf("unexpected charges: %d %v", len(charges), err)
	}
	for index, charge := range charges {
		if charge.Status != "settled" || charge.Points != []int64{8, 8, 12}[index] {
			t.Fatalf("step %d was not settled with the confirmed points: status=%s points=%d", index, charge.Status, charge.Points)
		}
	}
	mu.Lock()
	defer mu.Unlock()
	if len(requests) != 3 || requests[0].Prompt != "描绘 灯下的红伞" || requests[1].Prompt != "独立生成" || requests[2].Prompt != "融合两张参考图" || len(requests[2].Images) != 2 || !bytes.Equal(requests[2].Images[0], independent) || !bytes.Equal(requests[2].Images[1], first) {
		t.Fatalf("synthetic upstream requests did not preserve the prompt, order and original bytes: %+v", requests)
	}
}
