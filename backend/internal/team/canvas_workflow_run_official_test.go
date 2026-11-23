package team

import (
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"testing"
	"time"

	"infinite-canvas/backend/internal/beeftv"
	cw "infinite-canvas/backend/internal/canvasworkflow"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/workspace"
)

type workflowOfficialCatalog struct{}

func (workflowOfficialCatalog) ModelCatalog(_, _ string) (ModelCatalog, error) {
	return ModelCatalog{Models: []CatalogModel{{ModelKey: "beeftv::fixture-image", DisplayName: "测试图片", Capability: "image"}}}, nil
}

func TestTeamWorkflowOfficialChannelAdmission(t *testing.T) {
	var upstream *httptest.Server
	upstream = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		switch r.URL.Path {
		case "/api/oauth/device/code":
			_ = json.NewEncoder(w).Encode(map[string]any{"device_code": "fixture", "user_code": "ABCD-EFGH", "verification_uri": upstream.URL + "/desktop-auth", "expires_in": 60, "interval": 1})
		case "/api/oauth/device/token":
			_ = json.NewEncoder(w).Encode(map[string]any{"api_key": "fixture-key", "base_url": upstream.URL + "/v1", "key_name": "fixture", "token_id": 101, "market": "enterprise", "group": "enterprise", "account": map[string]any{"id": 7, "username": "fixture"}})
		case "/api/oauth/device/complete":
			_ = json.NewEncoder(w).Encode(map[string]any{"success": true})
		case "/v1/beeftv/connection":
			_ = json.NewEncoder(w).Encode(map[string]any{"market": "enterprise", "token_id": 101, "account": map[string]any{"id": 7, "username": "fixture"}})
		default:
			http.NotFound(w, r)
		}
	}))
	defer upstream.Close()
	t.Setenv(beeftv.TestOriginEnv, upstream.URL)
	f := newWorkflowRunFixture(t)
	dir := t.TempDir()
	store, err := workspace.NewProviderConfig(dir)
	if err != nil {
		t.Fatal(err)
	}
	connection, err := beeftv.New(beeftv.Options{DataDir: dir, Origin: upstream.URL, Provider: store, HTTPClient: upstream.Client(), OpenURL: func(string) error { return nil }, Sleep: func(time.Duration) {}, FetchCatalog: func(string, string) ([]beeftv.CatalogModel, error) {
		return []beeftv.CatalogModel{{ID: "fixture-image", ModelType: "image"}}, nil
	}})
	if err != nil {
		t.Fatal(err)
	}
	defer connection.Close()
	if _, err := connection.Start(context.Background()); err != nil {
		t.Fatal(err)
	}
	deadline := time.Now().Add(5 * time.Second)
	for connection.Status().State != beeftv.StateConnected && time.Now().Before(deadline) {
		time.Sleep(10 * time.Millisecond)
	}
	if connection.Status().State != beeftv.StateConnected {
		t.Fatal("synthetic official connection did not complete")
	}
	f.app.SetBeefTV(connection)
	config, _ := json.Marshal(map[string]any{"imageModel": "beeftv::fixture-image", "channels": []any{map[string]any{"id": "beeftv", "enabled": true, "baseUrl": upstream.URL + "/v1", "models": []string{"fixture-image"}, "modelProfiles": []any{map[string]any{"model": "fixture-image", "capability": "image", "protocol": "openai-image"}}}}})
	if err := f.app.SaveLocalModelConfig(config); err != nil {
		t.Fatal(err)
	}
	definition := cw.Definition{Version: 1, Nodes: []cw.Node{{ID: "picture", Title: "图片", Role: "operation", MediaType: "image", OperationID: "generate.image", OperationVersion: 1, Config: map[string]any{"modelOption": "beeftv::fixture-image", "prompt": "合成测试场景", "size": "1024x1024", "quality": "standard"}}}, OutputNodeIDs: []string{"picture"}}
	template, err := f.workspace.CreateWorkflow(f.token, cw.CreateRequest{Name: "官方图片工作流", Definition: definition}, workflowOfficialCatalog{})
	if err != nil {
		t.Fatal(err)
	}
	document, _ := json.Marshal(map[string]any{"id": "official-run-canvas", "revision": 0, "title": "合成画布", "nodes": []any{
		map[string]any{"id": "frame", "type": "reusable-workflow", "title": "工作流"},
		map[string]any{"id": "instance", "type": "workflow-control", "parentId": "frame", "metadata": map[string]any{"reusableWorkflow": map[string]any{"templateId": template.ID, "templateRevision": template.Revision, "definition": template.Definition}}},
		map[string]any{"id": "slot", "type": "image", "parentId": "frame", "metadata": map[string]any{"workflowSlot": map[string]any{"instanceId": "instance", "nodeId": "picture", "role": "operation", "mediaType": "image"}}},
	}, "connections": []any{}})
	created, err := f.workspace.CreateCanvas(f.token, document)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := points.New(f.db).SaveImageRates(1, []points.ImageRate{{ModelKey: "beeftv::fixture-image", Size: "1024x1024", Quality: "standard", PointsPerImage: 8}}, "owner"); err != nil {
		t.Fatal(err)
	}
	f.template = template
	f.request = TeamWorkflowStart{CanvasID: "official-run-canvas", InstanceID: "instance", CanvasRevision: created.Revision, TemplateRevision: template.Revision, ClientOperationID: "fixture-official-run"}
	run := f.start(t)
	confirmation := f.quote(t, run)
	if _, _, err := f.service.GrantPoints(f.team.ID, f.owner, "fund-official-run", 20, ""); err != nil {
		t.Fatal(err)
	}
	result, err := f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, confirmation, f.generation)
	if err != nil || result.Status != "running" || f.count(t, &model.TeamGenerationCharge{}) != 1 || f.count(t, &model.Task{}) != 1 {
		t.Fatalf("official channel confirmation: %+v %v", result, err)
	}
	replayed, err := f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, confirmation, f.generation)
	if err != nil || replayed.TaskID != result.TaskID || replayed.ChargeID != result.ChargeID {
		t.Fatalf("official channel replay: %+v %v", replayed, err)
	}
}
