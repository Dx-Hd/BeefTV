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
)

func TestTeamWorkflowTemplateRoutesAreScopedAndHaveNoExecution(t *testing.T) {
	db, err := database.Open(database.Config{Driver: "sqlite", DSN: filepath.Join(t.TempDir(), "workflow.db")})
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
	if err := db.Create(&model.Workspace{ID: "fixture-owner", Name: "fixture"}).Error; err != nil {
		t.Fatal(err)
	}
	service := team.New(db)
	first, err := service.Create("fixture-owner", "first")
	if err != nil {
		t.Fatal(err)
	}
	second, err := service.Create("fixture-owner", "second")
	if err != nil {
		t.Fatal(err)
	}
	join := func(group model.Team, login, role string) string {
		t.Helper()
		_, invitation, err := service.Invite(group.ID, team.Principal{WorkspaceID: "fixture-owner"}, role, time.Now().Add(time.Hour))
		if err != nil {
			t.Fatal(err)
		}
		_, token, err := service.Join(invitation, login, login, "fixture-passphrase")
		if err != nil {
			t.Fatal(err)
		}
		return token
	}
	editor := join(first, "editor", team.RoleEditor)
	viewer := join(first, "viewer", team.RoleViewer)
	outsider := join(second, "outsider", team.RoleEditor)
	workspace := team.NewCanvasWorkspace(db, canvas.New(repository.New(db), nil), nil, nil)
	router := TeamMemberHandler(service, nil, workspace, nil, nil, "fixture-owner")
	call := func(method, path string, body any, token string) *httptest.ResponseRecorder {
		t.Helper()
		data, err := json.Marshal(body)
		if err != nil {
			t.Fatal(err)
		}
		request := httptest.NewRequest(method, "http://localhost"+path, bytes.NewReader(data))
		request.Header.Set("Content-Type", "application/json")
		if token != "" {
			request.Header.Set("Authorization", "Bearer "+token)
		}
		response := httptest.NewRecorder()
		router.ServeHTTP(response, request)
		return response
	}
	definition := cw.Definition{
		Version: 1, PresentationVersion: 1,
		Nodes: []cw.Node{
			{ID: "input", Title: "输入", Role: "input", MediaType: "image"},
			{ID: "pick", Title: "选图", Role: "operation", MediaType: "image", OperationID: "image.select", OperationVersion: 1},
		},
		Edges: []cw.Edge{{From: "input", To: "pick", FromPort: "output", ToPort: "images"}}, OutputNodeIDs: []string{"pick"},
	}
	create := cw.CreateRequest{Name: "模板", Definition: definition}
	malicious := definition
	malicious.Nodes = append([]cw.Node(nil), definition.Nodes...)
	malicious.Nodes[0].OperationID = "generate.image"
	for _, request := range []struct {
		path string
		body any
	}{
		{"/api/team/canvas-workflows/validate", map[string]any{"definition": malicious}},
		{"/api/team/canvas-workflows", cw.CreateRequest{Name: "畸形", Definition: malicious}},
	} {
		if result := call("POST", request.path, request.body, editor); result.Code != http.StatusBadRequest {
			t.Fatalf("forged input operation at %s: %d %s", request.path, result.Code, result.Body.String())
		}
	}
	if response := call("GET", "/api/team/canvas-workflows", nil, ""); response.Code != http.StatusUnauthorized {
		t.Fatalf("anonymous list: %d", response.Code)
	}
	if response := call("POST", "/api/team/canvas-workflows", create, viewer); response.Code != http.StatusForbidden {
		t.Fatalf("viewer create: %d %s", response.Code, response.Body.String())
	}
	response := call("POST", "/api/team/canvas-workflows", create, editor)
	if response.Code != http.StatusOK {
		t.Fatalf("create: %d %s", response.Code, response.Body.String())
	}
	var created struct {
		Data cw.Template `json:"data"`
	}
	if err := json.Unmarshal(response.Body.Bytes(), &created); err != nil || created.Data.ID == "" {
		t.Fatalf("create response: %v", err)
	}
	id := created.Data.ID
	for _, path := range []string{"/api/team/canvas-workflows", "/api/team/canvas-workflows/" + id, "/api/team/canvas-workflows/" + id + "/editor", "/api/team/canvas-workflow-operations"} {
		result := call("GET", path, nil, viewer)
		if result.Code != http.StatusOK {
			t.Fatalf("viewer GET %s: %d %s", path, result.Code, result.Body.String())
		}
		for _, forbidden := range []string{"apiCost", "apiKey", "baseUrl", "recipeCipher"} {
			if strings.Contains(result.Body.String(), forbidden) {
				t.Fatalf("%s disclosed %s", path, forbidden)
			}
		}
	}
	for _, method := range []string{"GET", "PUT", "DELETE"} {
		result := call(method, "/api/team/canvas-workflows/"+id, cw.UpdateRequest{Name: "x", Definition: definition, ExpectedRevision: 1}, outsider)
		if result.Code != http.StatusNotFound {
			t.Fatalf("cross-team %s: %d %s", method, result.Code, result.Body.String())
		}
	}
	validation := map[string]any{"definition": definition, "templateId": id, "templateRevision": 1}
	if result := call("POST", "/api/team/canvas-workflows/validate", validation, editor); result.Code != http.StatusOK {
		t.Fatalf("validate: %d %s", result.Code, result.Body.String())
	}
	if result := call("POST", "/api/team/canvas-workflows/validate", validation, viewer); result.Code != http.StatusForbidden {
		t.Fatalf("viewer validation: %d", result.Code)
	}
	update := cw.UpdateRequest{Name: "更新", Definition: definition, ExpectedRevision: 1}
	if result := call("PUT", "/api/team/canvas-workflows/"+id, update, editor); result.Code != http.StatusOK {
		t.Fatalf("update: %d %s", result.Code, result.Body.String())
	}
	if result := call("PUT", "/api/team/canvas-workflows/"+id, update, editor); result.Code != http.StatusConflict {
		t.Fatalf("stale update: %d %s", result.Code, result.Body.String())
	}
	if result := call("GET", "/api/team/canvas-workflows/"+id+"/editor?revision=1", nil, viewer); result.Code != http.StatusOK || !strings.Contains(result.Body.String(), "模板") {
		t.Fatalf("old revision: %d %s", result.Code, result.Body.String())
	}
	for _, path := range []string{"/api/canvas-workflows", "/api/team/canvas-workflows/" + id + "/runs", "/api/team/canvas-workflow-runs/synthetic/retry"} {
		if result := call("POST", path, map[string]any{}, editor); result.Code != http.StatusNotFound {
			t.Fatalf("execution route %s: %d", path, result.Code)
		}
	}
	if result := call("DELETE", "/api/team/canvas-workflows/"+id, nil, editor); result.Code != http.StatusOK {
		t.Fatalf("delete: %d %s", result.Code, result.Body.String())
	}
	var runs, tasks, charges int64
	if err := db.Model(&model.CanvasWorkflowRun{}).Count(&runs).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Model(&model.Task{}).Count(&tasks).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Model(&model.TeamGenerationCharge{}).Count(&charges).Error; err != nil {
		t.Fatal(err)
	}
	if runs != 0 || tasks != 0 || charges != 0 {
		t.Fatalf("template API created run/task/charge: %d/%d/%d", runs, tasks, charges)
	}
}
