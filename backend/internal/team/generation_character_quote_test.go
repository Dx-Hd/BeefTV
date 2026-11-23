package team

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

func TestTeamCharacterMediaQuoteAndBatchAdmission(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
	type imageRequest struct {
		prompt string
		images [][]byte
		err    error
	}
	requests := make(chan imageRequest, 4)
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		captured := imageRequest{}
		if r.Method != http.MethodPost || r.URL.Path != "/v1/images/edits" {
			captured.err = errors.New("unexpected synthetic upstream path")
		} else if reader, err := r.MultipartReader(); err != nil {
			captured.err = err
		} else {
			for {
				part, err := reader.NextPart()
				if errors.Is(err, io.EOF) {
					break
				}
				if err != nil {
					captured.err = err
					break
				}
				data, err := io.ReadAll(part)
				if err != nil {
					captured.err = err
					break
				}
				switch part.FormName() {
				case "image":
					captured.images = append(captured.images, data)
				case "prompt":
					captured.prompt = string(data)
				}
			}
		}
		requests <- captured
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{"data":[{"b64_json":"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/a90AAAAASUVORK5CYII="}]}`))
	}))
	t.Cleanup(upstream.Close)
	members, db, group, owner := fixture(t)
	_, invite, err := members.Invite(group.ID, owner, RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, token, err := members.Join(invite, "character-quote-editor", "fixture", "fixture-password")
	if err != nil {
		t.Fatal(err)
	}
	local := app.NewLocal(repository.New(db), t.TempDir())
	t.Cleanup(func() { _ = local.Close() })
	config, err := json.Marshal(map[string]any{"imageModel": "fixture::image", "channels": []any{map[string]any{"id": "fixture", "enabled": true, "baseUrl": upstream.URL + "/v1", "apiKey": "fixture-only", "models": []string{"image"}, "modelProfiles": []any{map[string]any{"model": "image", "capability": "image", "protocol": "openai-image"}}}}})
	if err != nil {
		t.Fatal(err)
	}
	if err := local.SaveLocalModelConfig(config); err != nil {
		t.Fatal(err)
	}
	store := func(name string, shade uint8) (*model.Resource, []byte) {
		t.Helper()
		data := artCritiqueTestPNG(t, shade)
		resource, err := local.ResourceService().UploadLocalFile(group.ID, name+".png", int64(len(data)), "image", 2, 2, 0, bytes.NewReader(data))
		if err != nil {
			t.Fatal(err)
		}
		return resource, data
	}
	plain, plainPicture := store("plain", 12)
	character, picture := store("character", 23)
	for _, row := range []any{
		&model.Asset{ID: "character", UserID: group.ID, Title: "林默", Kind: "entity", Category: model.AssetCategoryCharacter, PrimaryVersionID: "v1"},
		&model.AssetVersion{ID: "v1", AssetID: "character", Version: 1, DefinitionJSON: `{"role":"原始设定"}`},
		&model.AssetRepresentation{ID: "appearance", TaskID: "appearance-task", AssetVersionID: "v1", ResourceID: character.ID, Role: "primary", MediaType: "image"},
	} {
		if err := db.Create(row).Error; err != nil {
			t.Fatal(err)
		}
	}
	workspace := NewCanvasWorkspace(db, local.CanvasService(), local.ResourceService(), local)
	plainAsset, err := json.Marshal(map[string]any{"id": "plain-asset", "kind": "image", "title": "plain", "coverUrl": "", "tags": []string{}, "data": map[string]any{"storageKey": "resource:" + plain.ID, "width": 2, "height": 2, "bytes": plain.Size, "mimeType": "image/png"}})
	if err != nil {
		t.Fatal(err)
	}
	if _, err := workspace.CreateAsset(token, plainAsset); err != nil {
		t.Fatal(err)
	}
	for _, canvasID := range []string{"character-single", "character-batch", "character-spaced", "character-text"} {
		prompt := "绘制 @[node:character-node] 与 @[node:plain]"
		if canvasID == "character-spaced" {
			prompt = "绘制 @角色 1 与 @图片1"
		}
		doc := map[string]any{"id": canvasID, "title": "fixture", "revision": 0, "nodes": []any{
			map[string]any{"id": "character-node", "type": "text", "metadata": map[string]any{"workflowKind": "character", "characterAssetId": "character"}},
			map[string]any{"id": "plain", "type": "image", "metadata": map[string]any{"assetId": "plain-asset", "storageKey": "resource:" + plain.ID}},
			map[string]any{"id": "target", "type": "image", "metadata": map[string]any{"model": "fixture::image", "prompt": prompt, "size": "1024x1024", "quality": "standard", "count": "1"}},
		}, "connections": []any{
			map[string]any{"id": "character-edge", "fromNodeId": "character-node", "toNodeId": "target"},
			map[string]any{"id": "plain-edge", "fromNodeId": "plain", "toNodeId": "target"},
		}}
		if canvasID == "character-text" {
			doc["nodes"] = append(doc["nodes"].([]any), map[string]any{"id": "text", "type": "text", "metadata": map[string]any{"content": "不可忽略的正文"}})
			doc["connections"] = append(doc["connections"].([]any), map[string]any{"id": "text-edge", "fromNodeId": "text", "toNodeId": "target"})
		}
		raw, err := json.Marshal(doc)
		if err != nil {
			t.Fatal(err)
		}
		if _, err := workspace.CreateCanvas(token, raw); err != nil {
			t.Fatal(err)
		}
	}
	if _, err := points.New(db).SaveImageRates(0, []points.ImageRate{{ModelKey: "fixture::image", Size: "1024x1024", Quality: "standard", PointsPerImage: 8, AllowReferenceImage: true, ReferenceRates: []points.ImageReferenceRate{{ReferenceImages: 2, PointsPerImage: 8}}}}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, _, err := members.GrantPoints(group.ID, owner, "character-fund", 100, ""); err != nil {
		t.Fatal(err)
	}
	g := NewGeneration(db, local, local.TaskService())
	g.characterMediaEnabled = false
	if _, err := g.Quote(token, "character-single", "target"); !errors.Is(err, ErrGenerationMode) {
		t.Fatalf("character quotation opened without the send fence: %v", err)
	}
	g.characterMediaEnabled = true
	if _, err := g.Quote(token, "character-text", "target"); !errors.Is(err, ErrGenerationMode) {
		t.Fatalf("unimplemented connected text was silently ignored: %v", err)
	}
	spaced, err := g.Quote(token, "character-spaced", "target")
	if err != nil || spaced.Pricing.ReferenceImages != 2 || !strings.HasPrefix(spaced.EffectivePrompt, "绘制 @图片2 与 @图片1") {
		t.Fatalf("spaced and numbered character quote: %+v %v", spaced, err)
	}
	quote, err := g.Quote(token, "character-single", "target")
	if err != nil || quote.PromptFingerprint == "" || quote.Pricing.ReferenceImages != 2 || !strings.HasPrefix(quote.EffectivePrompt, "绘制 @图片2 与 @图片1") {
		t.Fatalf("character quote: %+v %v", quote, err)
	}
	request := GenerationRequest{OperationID: "character-single-operation", CanvasID: quote.CanvasID, NodeID: quote.NodeID, CanvasRevision: quote.CanvasRevision, ConfigRevision: quote.ConfigRevision, RateRevision: quote.Pricing.RateRevision, PromptFingerprint: quote.PromptFingerprint}
	changed := append([]byte(nil), picture...)
	changed[len(changed)-1] ^= 1
	if _, err := local.ResourceService().WriteObject(character, "", bytes.NewReader(changed)); err != nil {
		t.Fatal(err)
	}
	if _, _, err := g.Submit(token, request); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("changed bytes were admitted using an old quote: %v", err)
	}
	if _, err := local.ResourceService().WriteObject(character, "", bytes.NewReader(picture)); err != nil {
		t.Fatal(err)
	}
	charge, replayed, err := g.Submit(token, request)
	if err != nil || replayed || len(charge.MediaCharacterProofHash) != 64 {
		t.Fatalf("character submit: %+v %v", charge, err)
	}
	var task model.Task
	if err := db.First(&task, "id = ?", charge.TaskID).Error; err != nil {
		t.Fatal(err)
	}
	var input struct {
		Character *model.TeamMediaCharacterContext `json:"teamCharacterContext"`
	}
	if json.Unmarshal([]byte(task.InputJSON), &input) != nil || input.Character == nil || input.Character.ProofHash != charge.MediaCharacterProofHash {
		t.Fatal("task did not persist the charged character proof")
	}
	if err := db.Transaction(func(tx *gorm.DB) error {
		return g.ValidateTeamMediaCharacterSendTx(context.Background(), tx, charge, task, input.Character)
	}); err != nil {
		t.Fatalf("submitted character task failed its send fence: %v", err)
	}
	batchQuote, err := g.QuoteBatch(token, "character-batch", []GenerationBatchItem{{NodeID: "target", Count: 2}})
	if err != nil || len(batchQuote.Items) != 1 {
		t.Fatalf("batch quote: %+v %v", batchQuote, err)
	}
	item := batchQuote.Items[0].Quote
	batch, err := g.SubmitBatch(token, GenerationBatchRequest{OperationID: "character-batch-operation", CanvasID: batchQuote.CanvasID, CanvasRevision: batchQuote.CanvasRevision, Items: []GenerationBatchItem{{NodeID: "target", Count: 2, ConfigRevision: item.ConfigRevision, RateRevision: item.Pricing.RateRevision, PromptFingerprint: item.PromptFingerprint}}})
	if err != nil || len(batch.Charges) != 2 || batch.Charges[0].MediaCharacterProofHash == "" || batch.Charges[0].MediaCharacterProofHash == batch.Charges[1].MediaCharacterProofHash {
		t.Fatalf("batch did not bind each clone: %+v %v", batch, err)
	}
	local.SetTeamMediaSkillSendPort(g)
	local.StartWorker()
	t.Cleanup(func() {
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		_ = local.StopWorker(ctx)
	})
	for i := 0; i < 3; i++ {
		select {
		case sent := <-requests:
			if sent.err != nil || sent.prompt != quote.EffectivePrompt || len(sent.images) != 2 || !bytes.Equal(sent.images[0], plainPicture) || !bytes.Equal(sent.images[1], picture) {
				t.Fatalf("actual dispatch differed from the quote: prompt=%q images=%d err=%v", sent.prompt, len(sent.images), sent.err)
			}
		case <-time.After(12 * time.Second):
			var tasks []model.Task
			if err := db.Where("id IN ?", []string{charge.TaskID, batch.Charges[0].TaskID, batch.Charges[1].TaskID}).Find(&tasks).Error; err != nil {
				t.Fatal(err)
			}
			for _, item := range tasks {
				t.Logf("task status=%s stage=%s error=%s", item.Status, item.Stage, item.Error)
			}
			t.Fatal("synthetic upstream did not receive all admitted image requests")
		}
	}
}
