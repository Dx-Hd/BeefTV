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

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/database"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/repository"
	"infinite-canvas/backend/internal/team"
)

func TestTeamBatchGenerationAPI(t *testing.T) {
	dir := t.TempDir()
	db, err := database.Open(database.Config{Driver: "sqlite", DSN: filepath.Join(dir, "team.db")})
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
	if err := db.Create(&model.Workspace{ID: "owner", Name: "owner"}).Error; err != nil {
		t.Fatal(err)
	}
	teams := team.New(db)
	group, err := teams.Create("owner", "团队")
	if err != nil {
		t.Fatal(err)
	}
	owner := team.Principal{WorkspaceID: "owner"}
	join := func(login, role string) string {
		t.Helper()
		_, invitation, err := teams.Invite(group.ID, owner, role, time.Now().Add(time.Hour))
		if err != nil {
			t.Fatal(err)
		}
		_, token, err := teams.Join(invitation, login, login, "fixture-password")
		if err != nil {
			t.Fatal(err)
		}
		return token
	}
	editor := join("batch-editor", team.RoleEditor)
	viewer := join("batch-viewer", team.RoleViewer)
	appService := app.NewLocal(repository.New(db), dir)
	t.Cleanup(func() { _ = appService.Close() })
	if err := appService.SaveLocalModelConfig([]byte(`{"imageModel":"fixture::image","channels":[{"id":"fixture","enabled":true,"baseUrl":"https://example.invalid/v1","apiKey":"test-only","models":["image"],"modelProfiles":[{"model":"image","capability":"image","protocol":"openai-image"}]}]}`)); err != nil {
		t.Fatal(err)
	}
	pricing := points.New(db)
	if _, err := pricing.SaveImageRates(0, []points.ImageRate{{ModelKey: "fixture::image", Size: "1024x1024", Quality: "standard", PointsPerImage: 8, APICostMicros: 400000}}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, _, err := teams.GrantPoints(group.ID, owner, "fund", 100, ""); err != nil {
		t.Fatal(err)
	}
	workspace := team.NewCanvasWorkspace(db, appService.CanvasService(), appService.ResourceService(), appService)
	if _, err := workspace.CreateCanvas(editor, json.RawMessage(`{"id":"batch-api","revision":0,"title":"图片","nodes":[{"id":"image","type":"image","position":{"x":0,"y":0},"metadata":{"model":"fixture::image","prompt":"fixture scene","size":"1024x1024","quality":"standard","count":"1"}}],"connections":[]}`)); err != nil {
		t.Fatal(err)
	}
	router := TeamMemberHandler(teams, pricing, workspace, team.NewGeneration(db, appService, appService.TaskService()), nil, "owner")
	call := func(method, path, token string, payload any) *httptest.ResponseRecorder {
		t.Helper()
		body, err := json.Marshal(payload)
		if err != nil {
			t.Fatal(err)
		}
		req := httptest.NewRequest(method, path, bytes.NewReader(body))
		req.Header.Set("Content-Type", "application/json")
		if token != "" {
			req.Header.Set("Authorization", "Bearer "+token)
		}
		response := httptest.NewRecorder()
		router.ServeHTTP(response, req)
		return response
	}
	if response := call("GET", "/api/team/generation/capabilities", editor, nil); response.Code != http.StatusOK || !strings.Contains(response.Body.String(), `"batch":true`) || !strings.Contains(response.Body.String(), `"advancedImage":true`) {
		t.Fatalf("batch capability: %d %s", response.Code, response.Body.String())
	}
	if response := call("GET", "/api/team/generation/capabilities", "", nil); response.Code != http.StatusUnauthorized {
		t.Fatalf("anonymous capability: %d", response.Code)
	}
	payload := map[string]any{"canvasId": "batch-api", "items": []any{map[string]any{"nodeId": "image", "count": 2}}}
	if response := call("POST", "/api/team/generation/batch/quote", viewer, payload); response.Code != http.StatusForbidden {
		t.Fatalf("viewer batch quote: %d %s", response.Code, response.Body.String())
	}
	response := call("POST", "/api/team/generation/batch/quote", editor, payload)
	var quote struct {
		Data team.GenerationBatchQuote `json:"data"`
	}
	if err := json.Unmarshal(response.Body.Bytes(), &quote); err != nil || response.Code != http.StatusOK || quote.Data.TotalPoints != 16 || quote.Data.TotalTasks != 2 || len(quote.Data.Items) != 1 {
		t.Fatalf("batch quote: %d %s %v", response.Code, response.Body.String(), err)
	}
	item := quote.Data.Items[0]
	request := team.GenerationBatchRequest{OperationID: "api-batch", CanvasID: quote.Data.CanvasID, CanvasRevision: quote.Data.CanvasRevision, Items: []team.GenerationBatchItem{{NodeID: item.Quote.NodeID, Count: item.Count, ConfigRevision: item.Quote.ConfigRevision, RateRevision: item.Quote.Pricing.RateRevision}}}
	submitted := call("POST", "/api/team/generation/batch/submit", editor, request)
	var result struct {
		Data team.GenerationBatchResult `json:"data"`
	}
	if err := json.Unmarshal(submitted.Body.Bytes(), &result); err != nil || submitted.Code != http.StatusOK || result.Data.Replayed || result.Data.Points != 16 || len(result.Data.Charges) != 2 {
		t.Fatalf("batch submit: %d %s %v", submitted.Code, submitted.Body.String(), err)
	}
	replayed := call("POST", "/api/team/generation/batch/submit", editor, request)
	if replayed.Code != http.StatusOK || !strings.Contains(replayed.Body.String(), `"replayed":true`) {
		t.Fatalf("batch replay: %d %s", replayed.Code, replayed.Body.String())
	}
	changed := request
	changed.Items = append([]team.GenerationBatchItem(nil), request.Items...)
	changed.Items[0].Count = 1
	if conflict := call("POST", "/api/team/generation/batch/submit", editor, changed); conflict.Code != http.StatusConflict {
		t.Fatalf("changed replay accepted: %d %s", conflict.Code, conflict.Body.String())
	}
	for _, value := range []*httptest.ResponseRecorder{response, submitted, replayed} {
		if strings.Contains(value.Body.String(), "apiCost") || strings.Contains(value.Body.String(), "400000") || strings.Contains(value.Body.String(), "test-only") {
			t.Fatalf("member response exposed internal data: %s", value.Body.String())
		}
	}
	account, err := teams.PointAccount(group.ID, owner)
	if err != nil || account.Account.Balance != 84 {
		t.Fatalf("batch charged more than once: %+v %v", account.Account, err)
	}
}
