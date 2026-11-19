package handler

import (
	"bytes"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"infinite-canvas/backend/internal/canvas"
	cw "infinite-canvas/backend/internal/canvasworkflow"
	"infinite-canvas/backend/internal/database"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"
	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
)

type workflowRunRouteCatalog struct{}

func (workflowRunRouteCatalog) ModelCatalog(_, _ string) (team.ModelCatalog, error) {
	return team.ModelCatalog{Models: []team.CatalogModel{{ModelKey: "fixture::image", DisplayName: "图片", Capability: "image"}}}, nil
}

func TestTeamWorkflowRunRoutesUseTeamRoles(t *testing.T) {
	db, err := database.Open(database.Config{Driver: "sqlite", DSN: filepath.Join(t.TempDir(), "route.db")})
	if err != nil {
		t.Fatal(err)
	}
	if err := database.ConfigurePool(db); err != nil {
		t.Fatal(err)
	}
	connection, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = connection.Close() })
	if err := database.MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	if err := db.AutoMigrate(&model.TeamCanvasWorkflowRun{}, &model.TeamCanvasWorkflowRunStep{}); err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&model.Workspace{ID: "owner", Name: "owner"}).Error; err != nil {
		t.Fatal(err)
	}
	service := team.New(db)
	group, err := service.Create("owner", "团队")
	if err != nil {
		t.Fatal(err)
	}
	otherGroup, err := service.Create("owner", "其他团队")
	if err != nil {
		t.Fatal(err)
	}
	join := func(teamID, login, role string) string {
		t.Helper()
		_, invite, err := service.Invite(teamID, team.Principal{WorkspaceID: "owner"}, role, time.Now().Add(time.Hour))
		if err != nil {
			t.Fatal(err)
		}
		_, token, err := service.Join(invite, login, login, "fixture-passphrase")
		if err != nil {
			t.Fatal(err)
		}
		return token
	}
	editor := join(group.ID, "route-editor", team.RoleEditor)
	viewer := join(group.ID, "route-viewer", team.RoleViewer)
	outsider := join(otherGroup.ID, "route-outsider", team.RoleEditor)
	workspace := team.NewCanvasWorkspace(db, canvas.New(repository.New(db), nil), nil, nil)
	definition := cw.Definition{Version: 1, Nodes: []cw.Node{{ID: "picture", Title: "图片", Role: "operation", MediaType: "image", OperationID: "generate.image", OperationVersion: 1,
		Config: map[string]any{"modelOption": "fixture::image", "prompt": "合成提示词", "size": "1024x1024", "quality": "standard"}}}, OutputNodeIDs: []string{"picture"}}
	template, err := workspace.CreateWorkflow(editor, cw.CreateRequest{Name: "运行接口", Definition: definition}, workflowRunRouteCatalog{})
	if err != nil {
		t.Fatal(err)
	}
	doc, _ := json.Marshal(map[string]any{"id": "canvas", "revision": 0, "title": "画布", "nodes": []any{
		map[string]any{"id": "frame", "type": "reusable-workflow"},
		map[string]any{"id": "instance", "type": "workflow-control", "parentId": "frame", "metadata": map[string]any{"reusableWorkflow": map[string]any{"templateId": template.ID, "templateRevision": template.Revision, "definition": template.Definition}}},
		map[string]any{"id": "slot", "type": "image", "parentId": "frame", "metadata": map[string]any{"workflowSlot": map[string]any{"instanceId": "instance", "nodeId": "picture", "role": "operation", "mediaType": "image"}}},
	}, "connections": []any{}})
	canvasRecord, err := workspace.CreateCanvas(editor, doc)
	if err != nil {
		t.Fatal(err)
	}
	router := gin.New()
	registerTeamWorkflowRunRoutes(router.Group("/api/team"), workspace, team.NewGeneration(db, nil, nil), func(c *gin.Context) string {
		return strings.TrimPrefix(c.GetHeader("Authorization"), "Bearer ")
	})
	call := func(method, path, token string, body any) *httptest.ResponseRecorder {
		t.Helper()
		raw, _ := json.Marshal(body)
		req := httptest.NewRequest(method, path, bytes.NewReader(raw))
		req.Header.Set("Content-Type", "application/json")
		if token != "" {
			req.Header.Set("Authorization", "Bearer "+token)
		}
		result := httptest.NewRecorder()
		router.ServeHTTP(result, req)
		return result
	}
	path := "/api/team/canvas-workflows/" + template.ID + "/runs"
	request := team.TeamWorkflowStart{CanvasID: "canvas", InstanceID: "instance", CanvasRevision: canvasRecord.Revision, TemplateRevision: template.Revision, ClientOperationID: "route-intent"}
	for _, item := range []struct {
		token  string
		status int
	}{{"", http.StatusUnauthorized}, {viewer, http.StatusForbidden}} {
		if got := call(http.MethodPost, path, item.token, request); got.Code != item.status {
			t.Fatalf("unauthorized start status %d: %s", got.Code, got.Body.String())
		}
	}
	start := call(http.MethodPost, path, editor, request)
	if start.Code != http.StatusOK {
		t.Fatalf("start status %d: %s", start.Code, start.Body.String())
	}
	var response struct {
		Data team.TeamWorkflowRun `json:"data"`
	}
	if err := json.Unmarshal(start.Body.Bytes(), &response); err != nil || response.Data.ID == "" || response.Data.Status != "waiting_confirmation" {
		t.Fatalf("start response: %s %v", start.Body.String(), err)
	}
	runPath := "/api/team/canvas-workflow-runs/" + response.Data.ID
	lookup := "/api/team/canvas-workflow-runs?canvasId=canvas&instanceId=instance"
	if got := call(http.MethodGet, lookup, viewer, nil); got.Code != http.StatusOK || !strings.Contains(got.Body.String(), response.Data.ID) {
		t.Fatalf("viewer could not find original run: %d %s", got.Code, got.Body.String())
	}
	if got := call(http.MethodGet, lookup, outsider, nil); got.Code != http.StatusOK || !strings.Contains(got.Body.String(), `"run":null`) {
		t.Fatalf("other team found run: %d %s", got.Code, got.Body.String())
	}
	if got := call(http.MethodGet, runPath, outsider, nil); got.Code != http.StatusNotFound {
		t.Fatalf("other team accessed run: %d %s", got.Code, got.Body.String())
	}
	if got := call(http.MethodGet, runPath, viewer, nil); got.Code != http.StatusOK {
		t.Fatalf("viewer could not inspect run: %d %s", got.Code, got.Body.String())
	}
	if got := call(http.MethodPost, runPath+"/cancel", viewer, nil); got.Code != http.StatusForbidden {
		t.Fatalf("viewer cancelled run: %d %s", got.Code, got.Body.String())
	}
	if got := call(http.MethodPost, runPath+"/recover-delivery", viewer, nil); got.Code != http.StatusForbidden {
		t.Fatalf("viewer recovered delivery: %d %s", got.Code, got.Body.String())
	}
	if got := call(http.MethodPost, runPath+"/confirm", editor, map[string]any{"canvasRevision": response.Data.CanvasRevision, "configRevision": 0, "rateRevision": 0}); got.Code != http.StatusBadRequest {
		t.Fatalf("confirmation without explicit points: %d %s", got.Code, got.Body.String())
	}
	cancel := call(http.MethodPost, runPath+"/cancel", editor, nil)
	if cancel.Code != http.StatusOK || !strings.Contains(cancel.Body.String(), `"status":"cancelled"`) {
		t.Fatalf("cancel: %d %s", cancel.Code, cancel.Body.String())
	}
	second := definition.Nodes[0]
	second.ID, second.Title = "picture2", "后续图片"
	chainDefinition := cw.Definition{Version: 1, Nodes: []cw.Node{definition.Nodes[0], second}, Edges: []cw.Edge{{From: "picture", To: "picture2", FromPort: "output", ToPort: "referenceImages"}}, OutputNodeIDs: []string{"picture2"}}
	chainTemplate, err := workspace.CreateWorkflow(editor, cw.CreateRequest{Name: "线性运行接口", Definition: chainDefinition}, workflowRunRouteCatalog{})
	if err != nil {
		t.Fatal(err)
	}
	chainDoc, _ := json.Marshal(map[string]any{"id": "chain-canvas", "revision": 0, "title": "画布", "nodes": []any{
		map[string]any{"id": "frame", "type": "reusable-workflow"},
		map[string]any{"id": "instance", "type": "workflow-control", "parentId": "frame", "metadata": map[string]any{"reusableWorkflow": map[string]any{"templateId": chainTemplate.ID, "templateRevision": chainTemplate.Revision, "definition": chainTemplate.Definition}}},
		map[string]any{"id": "slot", "type": "image", "parentId": "frame", "metadata": map[string]any{"workflowSlot": map[string]any{"instanceId": "instance", "nodeId": "picture", "role": "operation", "mediaType": "image"}}},
		map[string]any{"id": "slot2", "type": "image", "parentId": "frame", "metadata": map[string]any{"workflowSlot": map[string]any{"instanceId": "instance", "nodeId": "picture2", "role": "operation", "mediaType": "image"}}},
	}, "connections": []any{map[string]any{"id": "edge", "fromNodeId": "slot", "toNodeId": "slot2"}}})
	chainCanvas, err := workspace.CreateCanvas(editor, chainDoc)
	if err != nil {
		t.Fatal(err)
	}
	chainStart := call(http.MethodPost, "/api/team/canvas-workflows/"+chainTemplate.ID+"/runs", editor, team.TeamWorkflowStart{CanvasID: "chain-canvas", InstanceID: "instance", CanvasRevision: chainCanvas.Revision, TemplateRevision: chainTemplate.Revision, ClientOperationID: "chain-route"})
	var chainResponse struct {
		Data team.TeamWorkflowRun `json:"data"`
	}
	if err := json.Unmarshal(chainStart.Body.Bytes(), &chainResponse); err != nil || chainStart.Code != http.StatusOK || chainResponse.Data.StepCount != 2 || chainResponse.Data.StepOperationID == "" {
		t.Fatalf("chain start: %d %s %v", chainStart.Code, chainStart.Body.String(), err)
	}
	chainPath := "/api/team/canvas-workflow-runs/" + chainResponse.Data.ID
	if got := call(http.MethodPost, chainPath+"/next", viewer, map[string]any{"afterStepOperationId": chainResponse.Data.StepOperationID}); got.Code != http.StatusForbidden {
		t.Fatalf("viewer prepared next: %d %s", got.Code, got.Body.String())
	}
	if got := call(http.MethodPost, chainPath+"/next", outsider, map[string]any{"afterStepOperationId": chainResponse.Data.StepOperationID}); got.Code != http.StatusNotFound {
		t.Fatalf("other team prepared next: %d %s", got.Code, got.Body.String())
	}
	if got := call(http.MethodPost, chainPath+"/confirm", editor, map[string]any{"canvasRevision": chainResponse.Data.CanvasRevision, "configRevision": 0, "rateRevision": 0, "points": 0}); got.Code != http.StatusBadRequest {
		t.Fatalf("chain confirmation without step identity: %d %s", got.Code, got.Body.String())
	}
	if got := call(http.MethodPost, chainPath+"/cancel", editor, nil); got.Code != http.StatusOK || !strings.Contains(got.Body.String(), `"status":"cancelled"`) {
		t.Fatalf("chain cancel: %d %s", got.Code, got.Body.String())
	}
	var charges, tasks, personalRuns int64
	db.Model(&model.TeamGenerationCharge{}).Count(&charges)
	db.Model(&model.Task{}).Count(&tasks)
	db.Model(&model.CanvasWorkflowRun{}).Count(&personalRuns)
	if charges != 0 || tasks != 0 || personalRuns != 0 {
		t.Fatalf("route created charges, tasks, or personal runs: %d/%d/%d", charges, tasks, personalRuns)
	}
}
