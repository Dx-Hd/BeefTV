package handler

import (
	"bytes"
	"encoding/json"
	"fmt"
	"image"
	"image/png"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/artcritique"
	"infinite-canvas/backend/internal/database"
	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/operations"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/repository"
	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
	"gorm.io/gorm"
)

type artCritiqueHTTPBinder struct {
	base     operations.DomainBinder
	endpoint string
}
type artCritiqueHTTPDomain struct {
	operations.Domain
	endpoint string
}

func (b artCritiqueHTTPBinder) BindDomain(tx *gorm.DB) operations.Domain {
	return &artCritiqueHTTPDomain{Domain: b.base.BindDomain(tx), endpoint: b.endpoint}
}
func (d *artCritiqueHTTPDomain) TeamTextModel(key string) (generation.Config, int64, error) {
	if key != "fixture::vision" {
		return generation.Config{}, 0, team.ErrGenerationMode
	}
	return generation.Config{ChannelID: "fixture", Model: "vision", InterfaceType: "chat-completion", BaseURL: d.endpoint, APIKey: "fixture-key"}, 1, nil
}

func TestArtCritiqueHTTPRunsStagesAndRecoversDelivery(t *testing.T) {
	gin.SetMode(gin.TestMode)
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	var calls atomic.Int32
	modelServer := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		calls.Add(1)
		data, _ := io.ReadAll(r.Body)
		var body struct {
			ToolChoice struct {
				Function struct {
					Name string `json:"name"`
				} `json:"function"`
			} `json:"tool_choice"`
		}
		if json.Unmarshal(data, &body) != nil || !bytes.Contains(data, []byte(`"image_url"`)) {
			t.Error("invalid fixture multimodal request")
		}
		payload := `{"candidates":[]}`
		if body.ToolChoice.Function.Name == "analyze_art_scene" {
			payload = `{"scene":{"imageType":"landscape","style":[],"subjects":[],"intendedFocus":"风景","compositionType":[],"lightingType":[],"mood":"平静","estimatedIntent":"空间感","sceneDepth":"medium"}}`
		}
		w.Header().Set("Content-Type", "application/json")
		_, _ = fmt.Fprintf(w, `{"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"fake","type":"function","function":{"name":%q,"arguments":%q}}]}}]}`, body.ToolChoice.Function.Name, payload)
	}))
	defer modelServer.Close()
	db, err := database.Open(database.Config{Driver: "sqlite", DSN: filepath.Join(t.TempDir(), "art-http.db")})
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
	if err := db.AutoMigrate(&artcritique.Run{}, &artcritique.Stage{}); err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&model.Workspace{ID: "owner", Name: "owner"}).Error; err != nil {
		t.Fatal(err)
	}
	service := team.New(db)
	group, err := service.Create("owner", "合成团队")
	if err != nil {
		t.Fatal(err)
	}
	owner := team.Principal{WorkspaceID: "owner"}
	_, invite, err := service.Invite(group.ID, owner, team.RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, token, err := service.Join(invite, "editor", "编辑", "fixture-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	local := app.NewLocal(repository.New(db), t.TempDir())
	t.Cleanup(func() { _ = local.Close() })
	workspace := team.NewCanvasWorkspace(db, local.CanvasService(), local.ResourceService(), local)
	var picture bytes.Buffer
	if err := png.Encode(&picture, image.NewRGBA(image.Rect(0, 0, 2, 2))); err != nil {
		t.Fatal(err)
	}
	resource, err := local.ResourceService().UploadLocalFile(group.ID, "fixture.png", int64(picture.Len()), "image", 2, 2, 0, bytes.NewReader(picture.Bytes()))
	if err != nil {
		t.Fatal(err)
	}
	asset, _ := json.Marshal(map[string]any{"id": "http-asset", "kind": "image", "title": "测试", "coverUrl": "", "tags": []string{}, "data": map[string]any{"storageKey": "resource:" + resource.ID, "width": 2, "height": 2, "bytes": picture.Len(), "mimeType": "image/png"}})
	if _, err := workspace.CreateAsset(token, asset); err != nil {
		t.Fatal(err)
	}
	document, _ := json.Marshal(map[string]any{"id": "http-canvas", "revision": 0, "title": "测试", "nodes": []any{map[string]any{"id": "source", "type": "image", "title": "fixture", "metadata": map[string]any{"storageKey": "resource:" + resource.ID, "assetId": "http-asset"}}, map[string]any{"id": "critique", "type": "ai-art-critique", "metadata": map[string]any{}}}, "connections": []any{map[string]any{"id": "edge", "fromNodeId": "source", "toNodeId": "critique"}}})
	created, err := workspace.CreateCanvas(token, document)
	if err != nil {
		t.Fatal(err)
	}
	if _, _, err := service.GrantPoints(group.ID, owner, "fixture-funds", 30, ""); err != nil {
		t.Fatal(err)
	}
	names := []string{"analyze_art_scene", "review_art_composition", "review_art_color", "review_art_lighting", "review_art_structure", "aggregate_art_critique", "ground_art_critique_issues", "verify_art_critique", "generate_art_edit_prompts"}
	rates := []points.ArtCritiqueRate{}
	for _, name := range names {
		rates = append(rates, points.ArtCritiqueRate{ModelKey: "fixture::vision", Stage: name, PointsPerCall: 5, APICostMicros: 654321, MaxOutputTokens: 1000, MaxRequestBytes: 100000, MaxImageBytes: 10000, MaxImagePixels: 100})
	}
	if _, err := points.New(db).SaveArtCritiqueRates(0, rates, "owner"); err != nil {
		t.Fatal(err)
	}
	generator := team.NewGeneration(db, artCritiqueHTTPBinder{base: local, endpoint: modelServer.URL}, nil)
	router := TeamMemberHandler(service, points.New(db), workspace, generator, generator, owner.WorkspaceID)
	call := func(method, path string, payload any) *httptest.ResponseRecorder {
		var body []byte
		if payload != nil {
			body, _ = json.Marshal(payload)
		}
		req := httptest.NewRequest(method, path, bytes.NewReader(body))
		req.Header.Set("Authorization", "Bearer "+token)
		req.Header.Set("Content-Type", "application/json")
		response := httptest.NewRecorder()
		router.ServeHTTP(response, req)
		if strings.Contains(response.Body.String(), "fixture-key") || strings.Contains(response.Body.String(), "654321") || strings.Contains(response.Body.String(), "apiCost") || strings.Contains(response.Body.String(), modelServer.URL) {
			t.Fatalf("member response leaked private data: %s", response.Body.String())
		}
		return response
	}
	decode := func(response *httptest.ResponseRecorder, target any) {
		t.Helper()
		var envelope struct {
			Data json.RawMessage `json:"data"`
		}
		if response.Code != http.StatusOK || json.Unmarshal(response.Body.Bytes(), &envelope) != nil || json.Unmarshal(envelope.Data, target) != nil {
			t.Fatalf("HTTP response: %d %s", response.Code, response.Body.String())
		}
	}
	contractBytes, err := os.ReadFile("../team/art_critique_contract.json")
	if err != nil {
		t.Fatal(err)
	}
	var contract struct {
		Stages map[string]struct {
			System string          `json:"system"`
			Tool   json.RawMessage `json:"tool"`
		} `json:"stages"`
	}
	if json.Unmarshal(contractBytes, &contract) != nil {
		t.Fatal("invalid critique contract")
	}
	textBytes, err := os.ReadFile("../team/art_critique_test_texts.json")
	if err != nil {
		t.Fatal(err)
	}
	var texts map[string]string
	if json.Unmarshal(textBytes, &texts) != nil {
		t.Fatal("invalid critique fixture texts")
	}
	var lastRequest team.ArtCritiqueStageRequest
	var lastQuote team.ArtCritiqueStageQuote
	for _, name := range names[:5] {
		lastRequest = team.ArtCritiqueStageRequest{OperationID: "run:" + name, CanvasID: "http-canvas", CanvasRevision: created.Revision, NodeID: "critique", SourceNodeID: "source", ModelKey: "fixture::vision", Stage: name, System: contract.Stages[name].System, Text: texts[name], Tool: contract.Stages[name].Tool, MaxOutputTokens: 100}
		decode(call("POST", "/api/team/art-critique/quote", lastRequest), &lastQuote)
		if name == names[0] {
			reserved, replayed, err := workspace.ReserveArtCritiqueStage(token, generator, lastRequest, lastQuote, true)
			if err != nil || replayed || reserved.State != "ready" || calls.Load() != 0 {
				t.Fatalf("reserved stage: %+v replayed=%t calls=%d err=%v", reserved, replayed, calls.Load(), err)
			}
			var resumed team.ArtCritiqueReceipt
			decode(call("POST", "/api/team/art-critique/resume", map[string]any{"request": lastRequest}), &resumed)
			if resumed.State != "received" || calls.Load() != 1 {
				t.Fatalf("resumed stage: %+v calls=%d", resumed, calls.Load())
			}
			decode(call("POST", "/api/team/art-critique/resume", map[string]any{"request": lastRequest}), &resumed)
			if resumed.State != "received" || calls.Load() != 1 {
				t.Fatalf("replayed resume dispatched again: %+v calls=%d", resumed, calls.Load())
			}
			continue
		}
		var submitted struct {
			Receipt  team.ArtCritiqueReceipt `json:"receipt"`
			Replayed bool                    `json:"replayed"`
		}
		decode(call("POST", "/api/team/art-critique/submit", map[string]any{"request": lastRequest, "quote": lastQuote, "confirmed": true}), &submitted)
		if submitted.Replayed || submitted.Receipt.State != "received" {
			t.Fatalf("stage not received: %+v", submitted)
		}
	}
	var duplicate struct {
		Receipt  team.ArtCritiqueReceipt `json:"receipt"`
		Replayed bool                    `json:"replayed"`
	}
	decode(call("POST", "/api/team/art-critique/submit", map[string]any{"request": lastRequest, "quote": lastQuote, "confirmed": true}), &duplicate)
	if !duplicate.Replayed || duplicate.Receipt.State != "received" || calls.Load() != 5 {
		t.Fatalf("duplicate stage sent again: %+v calls=%d", duplicate, calls.Load())
	}
	state := json.RawMessage(`{"schemaVersion":1,"status":"completed","sourceNodeId":"source","sourceFingerprint":"fixture","lastRunId":"run","lastRunModel":"fixture::vision","analysisStage":"completed","updatedAt":"2026-01-01T00:00:00Z","report":{"schemaVersion":1,"rubricVersion":"2026-08-v1","sourceFingerprint":"fixture","createdAt":"2026-01-01T00:00:00Z","summary":"已完成对风景的多维检查，本轮未发现需要优先修改的可靠问题。","strengths":[],"issues":[],"scene":{"imageType":"landscape","style":[],"subjects":[],"intendedFocus":"风景","compositionType":[],"lightingType":[],"mood":"平静","estimatedIntent":"空间感","sceneDepth":"medium"}}}`)
	delivery := team.ArtCritiqueDeliveryRequest{RunID: "run", CanvasID: "http-canvas", CanvasRevision: created.Revision, NodeID: "critique", SourceNodeID: "source", ResourceID: resource.ID, ContentSHA256: lastQuote.ContentSHA256, State: state}
	forged := delivery
	forged.State = bytes.Replace(state, []byte("本轮未发现需要优先修改的可靠问题"), []byte("客户端伪造的结论"), 1)
	if response := call("POST", "/api/team/art-critique/apply", forged); response.Code != http.StatusConflict {
		t.Fatalf("forged report was accepted: %d %s", response.Code, response.Body.String())
	}
	if response := call("POST", "/api/team/art-critique/submit", map[string]any{"request": lastRequest, "quote": lastQuote, "confirmed": true, "response": map[string]any{"content": "forged"}}); response.Code != http.StatusBadRequest {
		t.Fatalf("client-provided stage result was accepted: %d %s", response.Code, response.Body.String())
	}
	var applied team.ArtCritiqueDeliveryReceipt
	decode(call("POST", "/api/team/art-critique/apply", delivery), &applied)
	if applied.Replayed || applied.Revision != created.Revision+1 {
		t.Fatalf("apply: %+v", applied)
	}
	var verification team.ArtCritiqueReportVerification
	decode(call("GET", "/api/team/art-critique/report?canvasId=http-canvas&nodeId=critique", nil), &verification)
	if verification.Status != "verified" || verification.RunID != "run" || verification.CanvasRevision != applied.Revision || len(verification.VerifiedState) == 0 {
		t.Fatalf("report verification: %+v", verification)
	}
	if _, _, err := workspace.CommitCanvas(token, "http-canvas", applied.Revision, json.RawMessage(`{"title":"后来编辑"}`)); err != nil {
		t.Fatal(err)
	}
	var recovered team.ArtCritiqueDeliveryReceipt
	decode(call("POST", "/api/team/art-critique/apply", delivery), &recovered)
	canvas, err := workspace.Canvas(token, "http-canvas")
	if err != nil || !recovered.Replayed || recovered.Revision != applied.Revision || !bytes.Contains(canvas, []byte("后来编辑")) || calls.Load() != 5 {
		t.Fatalf("delivery recovery: %+v %s %v", recovered, canvas, err)
	}
}
