package handler

import (
	"bytes"
	"context"
	"encoding/json"
	"image"
	"image/png"
	"io"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"infinite-canvas/backend/internal/beeftv"
	"infinite-canvas/backend/internal/database"
	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/operations"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
	"gorm.io/gorm"
)

type upscaleBatchRouteBinder struct{ source []byte }
type upscaleBatchRouteDomain struct {
	operations.Domain
	tx     *gorm.DB
	source []byte
}

func (b upscaleBatchRouteBinder) BindDomain(tx *gorm.DB) operations.Domain {
	return &upscaleBatchRouteDomain{tx: tx, source: b.source}
}

func (d *upscaleBatchRouteDomain) UserCanvasProject(userID, id string) (json.RawMessage, error) {
	var row model.CanvasProject
	if err := d.tx.Where("id = ? AND user_id = ?", id, userID).First(&row).Error; err != nil {
		return nil, err
	}
	return json.RawMessage(row.PayloadJSON), nil
}

func (d *upscaleBatchRouteDomain) OpenMediaResource(_ context.Context, userID, id string) (io.ReadCloser, error) {
	var row model.Resource
	if err := d.tx.Where("id = ? AND user_id = ? AND status = ?", id, userID, model.ResourceStatusReady).First(&row).Error; err != nil {
		return nil, err
	}
	return io.NopCloser(bytes.NewReader(d.source)), nil
}

func (d *upscaleBatchRouteDomain) CreateTeamUpscaleTask(teamID string, spec operations.TeamUpscaleTask) (*model.Task, error) {
	input := generation.Input{Mode: "image", Prompt: "AI 超分", Config: generation.Config{CredentialRef: beeftv.CredentialRef, MediaProtocolVersion: beeftv.MediaProtocolVersion, Model: spec.ModelID}, Upscale: &generation.UpscaleOptions{Factor: spec.Scale, OutputFormat: spec.OutputFormat}, Metadata: map[string]any{"nodeId": spec.OutputNodeID, "clientOperationId": spec.OperationKey}, ReferenceImages: []generation.Media{{ID: spec.SourceNodeID, StorageKey: "resource:" + spec.ResourceID, MimeType: spec.SourceMIME, Width: int(spec.SourceWidth), Height: int(spec.SourceHeight)}}}
	encoded, _ := json.Marshal(input)
	task := model.Task{ID: "task-" + spec.OutputNodeID, UserID: teamID, ProjectID: spec.CanvasID, Type: "canvas_image", Operation: "media.upscale.topaz", Status: model.TaskStatusQueued, RouteRun: 1, InputJSON: string(encoded)}
	if err := d.tx.Create(&task).Error; err != nil {
		return nil, err
	}
	var row model.CanvasProject
	if err := d.tx.Where("id = ? AND user_id = ?", spec.CanvasID, teamID).First(&row).Error; err != nil {
		return nil, err
	}
	var doc map[string]any
	if err := json.Unmarshal([]byte(row.PayloadJSON), &doc); err != nil {
		return nil, err
	}
	for _, value := range doc["nodes"].([]any) {
		node := value.(map[string]any)
		if node["id"] == spec.OutputNodeID {
			node["metadata"] = map[string]any{"taskId": task.ID, "status": "loading"}
		}
	}
	doc["revision"] = spec.CanvasRevision + 1
	encoded, _ = json.Marshal(doc)
	result := d.tx.Model(&model.CanvasProject{}).Where("id = ? AND user_id = ? AND revision = ?", spec.CanvasID, teamID, spec.CanvasRevision).Updates(map[string]any{"payload_json": string(encoded), "revision": spec.CanvasRevision + 1})
	if result.Error != nil {
		return nil, result.Error
	}
	if result.RowsAffected != 1 {
		return nil, team.ErrGenerationChanged
	}
	return &task, nil
}

func TestTeamUpscaleBatchRoutes(t *testing.T) {
	gin.SetMode(gin.TestMode)
	db, err := database.Open(database.Config{Driver: "sqlite", DSN: filepath.Join(t.TempDir(), "upscale-api.db")})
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
	service := team.New(db)
	group, err := service.Create("owner", "fixture")
	if err != nil {
		t.Fatal(err)
	}
	owner := team.Principal{WorkspaceID: "owner"}
	join := func(login, role string) string {
		t.Helper()
		_, invite, err := service.Invite(group.ID, owner, role, time.Now().Add(time.Hour))
		if err != nil {
			t.Fatal(err)
		}
		_, token, err := service.Join(invite, login, login, "synthetic-password")
		if err != nil {
			t.Fatal(err)
		}
		return token
	}
	editor, other, viewer := join("editor", team.RoleEditor), join("other", team.RoleEditor), join("viewer", team.RoleViewer)
	if _, _, err := service.GrantPoints(group.ID, owner, "fund", 100, ""); err != nil {
		t.Fatal(err)
	}
	var encoded bytes.Buffer
	if err := png.Encode(&encoded, image.NewNRGBA(image.Rect(0, 0, 3, 2))); err != nil {
		t.Fatal(err)
	}
	for _, id := range []string{"source-1", "source-2"} {
		if err := db.Create(&model.Resource{ID: id, UserID: group.ID, Kind: "image", Status: model.ResourceStatusReady, MimeType: "image/png", Width: 1, Height: 1}).Error; err != nil {
			t.Fatal(err)
		}
	}
	raw := `{"id":"canvas","revision":1,"nodes":[{"id":"source-node-1","type":"image","metadata":{"status":"success","storageKey":"resource:source-1"}},{"id":"source-node-2","type":"image","metadata":{"status":"success","storageKey":"resource:source-2"}},{"id":"processor","type":"upscale","metadata":{"upscale":{"channelId":"beeftv","scale":2,"image":{"mode":"precision","model":"Standard V2","outputFormat":"png"}}}},{"id":"output-1","type":"image","metadata":{}},{"id":"output-2","type":"image","metadata":{}}],"connections":[{"fromNodeId":"source-node-1","toNodeId":"processor"},{"fromNodeId":"source-node-2","toNodeId":"processor"},{"fromNodeId":"processor","toNodeId":"output-1"},{"fromNodeId":"processor","toNodeId":"output-2"}]}`
	if err := db.Create(&model.CanvasProject{ID: "canvas", UserID: group.ID, Revision: 1, PayloadJSON: raw}).Error; err != nil {
		t.Fatal(err)
	}
	generator := team.NewGeneration(db, upscaleBatchRouteBinder{source: encoded.Bytes()}, nil)
	router := gin.New()
	RegisterTeamUpscaleRoutes(router.Group("/api/team"), generator)
	call := func(method, path, token string, payload any) *httptest.ResponseRecorder {
		t.Helper()
		body, err := json.Marshal(payload)
		if err != nil {
			t.Fatal(err)
		}
		req := httptest.NewRequest(method, path, bytes.NewReader(body))
		if token != "" {
			req.Header.Set("Authorization", "Bearer "+token)
		}
		response := httptest.NewRecorder()
		router.ServeHTTP(response, req)
		return response
	}
	base := "/api/team/upscale/batch"
	items := []team.UpscaleBatchItem{{ProcessorNodeID: "processor", SourceNodeID: "source-node-1", OutputNodeID: "output-1"}, {ProcessorNodeID: "processor", SourceNodeID: "source-node-2", OutputNodeID: "output-2"}}
	payload := team.UpscaleBatchQuoteRequest{CanvasID: "canvas", Items: items}
	if response := call(http.MethodPost, base+"/quote", viewer, payload); response.Code != http.StatusForbidden {
		t.Fatalf("viewer quote: %d %s", response.Code, response.Body.String())
	}
	if response := call(http.MethodPost, base+"/quote", editor, payload); response.Code != http.StatusBadRequest {
		t.Fatalf("unpriced quote: %d %s", response.Code, response.Body.String())
	}
	if response := call(http.MethodPost, base+"/quote", editor, map[string]any{"canvasId": "canvas", "items": items, "unexpected": true}); response.Code != http.StatusBadRequest {
		t.Fatalf("unknown field: %d %s", response.Code, response.Body.String())
	}
	if _, err := points.New(db).SaveUpscaleRates(0, []points.UpscaleRate{{MediaType: "image", Mode: "precision", Model: "Standard V2", Scale: 2, OutputFormat: "png", MaxSourcePixels: 6, PointsPerUnit: 8, APICostMicros: 400000}}, "owner"); err != nil {
		t.Fatal(err)
	}
	response := call(http.MethodPost, base+"/quote", editor, payload)
	var quoted struct {
		Data team.UpscaleBatchQuote `json:"data"`
	}
	if err := json.Unmarshal(response.Body.Bytes(), &quoted); err != nil || response.Code != http.StatusOK || quoted.Data.TotalPoints != 16 || len(quoted.Data.Items) != 2 {
		t.Fatalf("quote: %d %s %v", response.Code, response.Body.String(), err)
	}
	request := team.UpscaleBatchRequest{OperationID: "route-op", CanvasID: "canvas", CanvasRevision: quoted.Data.CanvasRevision}
	for index, item := range items {
		request.Items = append(request.Items, team.UpscaleBatchRequestItem{UpscaleBatchItem: item, RateRevision: quoted.Data.Items[index].Pricing.RateRevision, QuoteHash: quoted.Data.Items[index].QuoteHash})
	}
	if missing := call(http.MethodGet, base+"/by-operation/route-op", editor, nil); missing.Code != http.StatusNotFound {
		t.Fatalf("missing operation: %d %s", missing.Code, missing.Body.String())
	}
	submitted := call(http.MethodPost, base+"/submit", editor, request)
	var result struct {
		Data team.UpscaleBatchResult `json:"data"`
	}
	if err := json.Unmarshal(submitted.Body.Bytes(), &result); err != nil || submitted.Code != http.StatusOK || result.Data.Points != 16 || result.Data.Replayed || len(result.Data.Charges) != 2 {
		t.Fatalf("submit: %d %s %v", submitted.Code, submitted.Body.String(), err)
	}
	lookup := call(http.MethodGet, base+"/by-operation/route-op", editor, nil)
	var recovered struct {
		Data team.UpscaleBatchResult `json:"data"`
	}
	if err := json.Unmarshal(lookup.Body.Bytes(), &recovered); err != nil || lookup.Code != http.StatusOK || !recovered.Data.Replayed || len(recovered.Data.Charges) != 2 || recovered.Data.Charges[0].ID != result.Data.Charges[0].ID || recovered.Data.Charges[1].ID != result.Data.Charges[1].ID {
		t.Fatalf("lookup: %d %s %v", lookup.Code, lookup.Body.String(), err)
	}
	if unauthorized := call(http.MethodGet, base+"/by-operation/route-op", other, nil); unauthorized.Code != http.StatusForbidden {
		t.Fatalf("other member lookup: %d %s", unauthorized.Code, unauthorized.Body.String())
	}
	if unauthorized := call(http.MethodGet, base+"/by-operation/route-op", "", nil); unauthorized.Code != http.StatusUnauthorized {
		t.Fatalf("anonymous lookup: %d %s", unauthorized.Code, unauthorized.Body.String())
	}
	for _, value := range []*httptest.ResponseRecorder{response, submitted, lookup} {
		if strings.Contains(value.Body.String(), "apiCost") || strings.Contains(value.Body.String(), "400000") {
			t.Fatalf("member saw owner cost: %s", value.Body.String())
		}
	}
	var tasks, charges int64
	if err := db.Model(&model.Task{}).Where("user_id = ?", group.ID).Count(&tasks).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Model(&model.TeamGenerationCharge{}).Where("team_id = ?", group.ID).Count(&charges).Error; err != nil {
		t.Fatal(err)
	}
	var account model.TeamPointAccount
	if err := db.First(&account, "team_id = ?", group.ID).Error; err != nil {
		t.Fatal(err)
	}
	if tasks != 2 || charges != 2 || account.Balance != 84 {
		t.Fatalf("lookup changed batch: tasks=%d charges=%d balance=%d", tasks, charges, account.Balance)
	}
}
