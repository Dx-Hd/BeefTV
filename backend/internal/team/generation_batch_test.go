package team

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"image"
	"image/color"
	"image/png"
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
)

func TestGenerationBatchAtomicReservationAndReplay(t *testing.T) {
	s, db, group, owner := fixture(t)
	_, invitation, err := s.Invite(group.ID, owner, RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	member, token, err := s.Join(invitation, "batch-editor", "编辑", "a-secure-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	appService := app.NewLocal(repository.New(db), t.TempDir())
	t.Cleanup(func() { _ = appService.Close() })
	if err := appService.SaveLocalModelConfig([]byte(`{"imageModel":"fixture::image","channels":[{"id":"fixture","enabled":true,"baseUrl":"https://example.invalid/v1","apiKey":"test-only","models":["image"],"modelProfiles":[{"model":"image","capability":"image","protocol":"openai-image"}]}]}`)); err != nil {
		t.Fatal(err)
	}
	workspace := NewCanvasWorkspace(db, appService.CanvasService(), appService.ResourceService(), appService)
	document := json.RawMessage(`{"id":"batch-canvas","revision":0,"title":"批量","nodes":[{"id":"first","type":"image","title":"第一张","position":{"x":10.5,"y":20.25},"metadata":{"model":"fixture::image","prompt":"first scene","size":"1024x1024","quality":"standard","count":"1","extension":{"exact":9007199254740993123,"nested":[9007199254740993125]}}},{"id":"second","type":"image","title":"第二张","position":{"x":0,"y":300},"metadata":{"model":"fixture::image","prompt":"second scene","size":"1024x1024","quality":"standard","count":"1"}}],"connections":[]}`)
	if _, err := workspace.CreateCanvas(token, document); err != nil {
		t.Fatal(err)
	}
	if _, err := points.New(db).SaveImageRates(0, []points.ImageRate{{ModelKey: "fixture::image", Size: "1024x1024", Quality: "standard", PointsPerImage: 8, APICostMicros: 400000}}, "owner"); err != nil {
		t.Fatal(err)
	}
	generation := NewGeneration(db, appService, appService.TaskService())
	items := []GenerationBatchItem{{NodeID: "first", Count: 2}, {NodeID: "second", Count: 1}}
	quote, err := generation.QuoteBatch(token, "batch-canvas", items)
	if err != nil || quote.TotalTasks != 3 || quote.TotalPoints != 24 || len(quote.Items) != 2 {
		t.Fatalf("batch quote: %+v %v", quote, err)
	}
	publicQuote, _ := json.Marshal(quote)
	if strings.Contains(string(publicQuote), "apiCost") || strings.Contains(string(publicQuote), "400000") {
		t.Fatalf("batch quote exposed API cost: %s", publicQuote)
	}
	request := GenerationBatchRequest{OperationID: "batch-operation", CanvasID: quote.CanvasID, CanvasRevision: quote.CanvasRevision}
	for _, item := range quote.Items {
		request.Items = append(request.Items, GenerationBatchItem{NodeID: item.Quote.NodeID, Count: item.Count, ConfigRevision: item.Quote.ConfigRevision, RateRevision: item.Quote.Pricing.RateRevision})
	}
	if _, err := generation.SubmitBatch(token, request); !errors.Is(err, ErrGenerationFunds) {
		t.Fatalf("insufficient funds accepted: %v", err)
	}
	if _, _, err := s.GrantPoints(group.ID, owner, "batch-fund", 100, ""); err != nil {
		t.Fatal(err)
	}
	limit := int64(23)
	if err := s.SetMemberPointLimit(group.ID, member.ID, owner, &limit, 0); err != nil {
		t.Fatal(err)
	}
	if _, err := generation.SubmitBatch(token, request); !errors.Is(err, ErrGenerationQuota) {
		t.Fatalf("member limit accepted entire batch: %v", err)
	}
	limit = 24
	if err := s.SetMemberPointLimit(group.ID, member.ID, owner, &limit, 1); err != nil {
		t.Fatal(err)
	}
	stale := request
	stale.CanvasRevision++
	if _, err := generation.SubmitBatch(token, stale); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("stale batch accepted: %v", err)
	}
	if err := db.Exec("CREATE TRIGGER fail_second_batch_charge BEFORE INSERT ON dxtv_team_generation_charges WHEN (SELECT COUNT(*) FROM dxtv_team_generation_charges) >= 1 BEGIN SELECT RAISE(ABORT, 'fixture failure'); END").Error; err != nil {
		t.Fatal(err)
	}
	if _, err := generation.SubmitBatch(token, request); err == nil {
		t.Fatal("injected batch accounting failure succeeded")
	}
	var tasks, charges, receipts int64
	if err := db.Model(&model.Task{}).Where("user_id = ?", group.ID).Count(&tasks).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Model(&model.TeamGenerationCharge{}).Where("team_id = ?", group.ID).Count(&charges).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Model(&model.TeamGenerationBatch{}).Where("team_id = ?", group.ID).Count(&receipts).Error; err != nil {
		t.Fatal(err)
	}
	account, err := s.PointAccount(group.ID, owner)
	if err != nil || account.Account.Balance != 100 || tasks != 0 || charges != 0 || receipts != 0 {
		t.Fatalf("failed batch was not rolled back: balance=%d tasks=%d charges=%d receipts=%d err=%v", account.Account.Balance, tasks, charges, receipts, err)
	}
	saved, err := workspace.Canvas(token, request.CanvasID)
	if err != nil {
		t.Fatal(err)
	}
	var doc struct {
		Revision int64 `json:"revision"`
		Nodes    []struct {
			ID string `json:"id"`
		} `json:"nodes"`
	}
	if json.Unmarshal(saved, &doc) != nil || doc.Revision != request.CanvasRevision || len(doc.Nodes) != 2 {
		t.Fatalf("failed batch modified the canvas: %s", saved)
	}
	if err := db.Exec("DROP TRIGGER fail_second_batch_charge").Error; err != nil {
		t.Fatal(err)
	}
	result, err := generation.SubmitBatch(token, request)
	if err != nil || result.Replayed || result.Points != 24 || len(result.Charges) != 3 {
		t.Fatalf("batch submit: %+v %v", result, err)
	}
	canvasAfterBatch, err := workspace.Canvas(token, request.CanvasID)
	if err != nil {
		t.Fatal(err)
	}
	var batchDocument struct {
		Nodes []struct {
			ID       string `json:"id"`
			Position struct {
				X float64 `json:"x"`
				Y float64 `json:"y"`
			} `json:"position"`
			Metadata struct {
				Extension struct {
					Exact  json.Number   `json:"exact"`
					Nested []json.Number `json:"nested"`
				} `json:"extension"`
			} `json:"metadata"`
		} `json:"nodes"`
	}
	if err := json.Unmarshal(canvasAfterBatch, &batchDocument); err != nil {
		t.Fatal(err)
	}
	var originalPreserved, copyPositioned bool
	for _, node := range batchDocument.Nodes {
		if node.ID == "first" {
			originalPreserved = node.Metadata.Extension.Exact == "9007199254740993123" && len(node.Metadata.Extension.Nested) == 1 && node.Metadata.Extension.Nested[0] == "9007199254740993125"
		}
		if node.ID == result.Charges[1].NodeID {
			copyPositioned = node.Position.X == 310.5 && node.Position.Y == 20.25
		}
	}
	if !originalPreserved || !copyPositioned {
		t.Fatalf("batch changed unrelated values or copy position: original=%v copy=%v canvas=%s", originalPreserved, copyPositioned, canvasAfterBatch)
	}
	uniqueNodes, uniqueTasks := map[string]bool{}, map[string]bool{}
	for _, charge := range result.Charges {
		if charge.Points != 8 || charge.APICostMicros != 400000 || charge.Status != "reserved" || uniqueNodes[charge.NodeID] || uniqueTasks[charge.TaskID] {
			t.Fatalf("invalid batch charge: %+v", charge)
		}
		uniqueNodes[charge.NodeID], uniqueTasks[charge.TaskID] = true, true
	}
	replay, err := generation.SubmitBatch(token, request)
	if err != nil || !replay.Replayed || len(replay.Charges) != 3 {
		t.Fatalf("batch replay: %+v %v", replay, err)
	}
	for index := range replay.Charges {
		if replay.Charges[index].ID != result.Charges[index].ID {
			t.Fatal("replay created a different charge")
		}
	}
	changed := request
	changed.Items = append([]GenerationBatchItem(nil), request.Items...)
	changed.Items[0].Count = 1
	if _, err := generation.SubmitBatch(token, changed); !errors.Is(err, ErrPointOperationConflict) {
		t.Fatalf("changed operation replay accepted: %v", err)
	}
	cancelled, err := generation.Cancel(context.Background(), token, result.Charges[0].TaskID)
	if err != nil || cancelled.Charge.Status != "refunded" {
		t.Fatalf("individual cancellation: %+v %v", cancelled, err)
	}
	for _, charge := range result.Charges[1:] {
		status, err := generation.Status(token, charge.ID)
		if err != nil || status.Charge.Status != "reserved" {
			t.Fatalf("cancellation affected another result: %+v %v", status, err)
		}
	}
	account, err = s.PointAccount(group.ID, owner)
	if err != nil || account.Account.Balance != 84 {
		t.Fatalf("partial batch balance: %+v %v", account.Account, err)
	}
}

func TestGenerationBatchAdvancedImagePricingReservationAndReplay(t *testing.T) {
	s, db, group, owner := fixture(t)
	_, invitation, err := s.Invite(group.ID, owner, RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, token, err := s.Join(invitation, "advanced-batch-editor", "编辑", "fixture-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	appService := app.NewLocal(repository.New(db), t.TempDir())
	t.Cleanup(func() { _ = appService.Close() })
	if err := appService.SaveLocalModelConfig([]byte(`{"imageModel":"fixture::image","channels":[{"id":"fixture","enabled":true,"baseUrl":"https://example.invalid/v1","apiKey":"synthetic","models":["image"],"modelProfiles":[{"model":"image","capability":"image","protocol":"openai-image"}]}]}`)); err != nil {
		t.Fatal(err)
	}
	workspace := NewCanvasWorkspace(db, appService.CanvasService(), appService.ResourceService(), appService)
	keys := map[string]string{}
	for _, item := range []struct {
		id    string
		pixel color.RGBA
	}{{"source", color.RGBA{R: 200, A: 255}}, {"mask", color.RGBA{G: 100, A: 100}}} {
		pixels := image.NewRGBA(image.Rect(0, 0, 2, 2))
		pixels.SetRGBA(0, 0, item.pixel)
		var data bytes.Buffer
		if err := png.Encode(&data, pixels); err != nil {
			t.Fatal(err)
		}
		resource, err := appService.ResourceService().UploadLocalFile(group.ID, item.id+".png", int64(data.Len()), "image", 2, 2, 0, bytes.NewReader(data.Bytes()))
		if err != nil {
			t.Fatal(err)
		}
		keys[item.id] = "resource:" + resource.ID
		asset, _ := json.Marshal(map[string]any{"id": "asset-" + item.id, "kind": "image", "title": item.id, "coverUrl": "", "tags": []string{}, "data": map[string]any{"storageKey": keys[item.id], "width": 2, "height": 2, "bytes": data.Len(), "mimeType": "image/png"}})
		if _, err := workspace.CreateAsset(token, asset); err != nil {
			t.Fatal(err)
		}
	}
	document, _ := json.Marshal(map[string]any{
		"id": "advanced-batch", "revision": 0, "title": "高级图片批量",
		"nodes": []any{
			map[string]any{"id": "source", "type": "image", "metadata": map[string]any{"status": "success", "assetId": "asset-source", "storageKey": keys["source"]}},
			map[string]any{"id": "mask", "type": "image", "metadata": map[string]any{"status": "success", "assetId": "asset-mask", "storageKey": keys["mask"]}},
			map[string]any{"id": "target", "type": "image", "title": "绘制", "position": map[string]any{"x": 0, "y": 0}, "metadata": map[string]any{"model": "fixture::image", "prompt": "synthetic scene", "size": "1024x1024", "quality": "standard", "count": "1", "imageMaskNodeId": "mask", "transparentBackground": "true"}},
		},
		"connections": []any{map[string]any{"id": "source-edge", "fromNodeId": "source", "toNodeId": "target"}},
	})
	if _, err := workspace.CreateCanvas(token, document); err != nil {
		t.Fatal(err)
	}
	if _, _, err := s.GrantPoints(group.ID, owner, "advanced-fund", 100, ""); err != nil {
		t.Fatal(err)
	}
	rate := points.ImageRate{ModelKey: "fixture::image", Size: "1024x1024", Quality: "standard", PointsPerImage: 8, APICostMicros: 400000, AllowReferenceImage: true}
	pricing := points.New(db)
	if _, err := pricing.SaveImageRates(0, []points.ImageRate{rate}, "owner"); err != nil {
		t.Fatal(err)
	}
	generation := NewGeneration(db, appService, appService.TaskService())
	items := []GenerationBatchItem{{NodeID: "target", Count: 2}}
	if _, err := generation.QuoteBatch(token, "advanced-batch", items); !errors.Is(err, ErrGenerationPricing) {
		t.Fatalf("unpriced advanced batch quoted: %v", err)
	}
	revision, err := workspace.CanvasRevision(token, "advanced-batch")
	if err != nil {
		t.Fatal(err)
	}
	unpriced := GenerationBatchRequest{OperationID: "unpriced-advanced", CanvasID: "advanced-batch", CanvasRevision: revision, Items: items}
	if _, err := generation.SubmitBatch(token, unpriced); !errors.Is(err, ErrGenerationPricing) {
		t.Fatalf("unpriced advanced batch submitted: %v", err)
	}
	assertState := func(expectedBalance int64, expectedTasks, expectedCharges, expectedReceipts int64) {
		t.Helper()
		account, err := s.PointAccount(group.ID, owner)
		if err != nil {
			t.Fatal(err)
		}
		var tasks, charges, receipts int64
		if err := db.Model(&model.Task{}).Where("user_id = ?", group.ID).Count(&tasks).Error; err != nil {
			t.Fatal(err)
		}
		if err := db.Model(&model.TeamGenerationCharge{}).Where("team_id = ?", group.ID).Count(&charges).Error; err != nil {
			t.Fatal(err)
		}
		if err := db.Model(&model.TeamGenerationBatch{}).Where("team_id = ?", group.ID).Count(&receipts).Error; err != nil {
			t.Fatal(err)
		}
		if account.Account.Balance != expectedBalance || tasks != expectedTasks || charges != expectedCharges || receipts != expectedReceipts {
			t.Fatalf("unexpected batch state: balance=%d tasks=%d charges=%d receipts=%d", account.Account.Balance, tasks, charges, receipts)
		}
	}
	assertState(100, 0, 0, 0)
	rate.AdvancedRates = []points.ImageAdvancedRate{{ReferenceImages: 1, HasMask: true, TransparentBackground: true, PointsPerImage: 20, APICostMicros: 1100000}}
	if _, err := pricing.SaveImageRates(1, []points.ImageRate{rate}, "owner"); err != nil {
		t.Fatal(err)
	}
	quote, err := generation.QuoteBatch(token, "advanced-batch", items)
	if err != nil || quote.TotalTasks != 2 || quote.TotalPoints != 40 || len(quote.Items) != 1 || quote.Items[0].Quote.Pricing.Points != 20 || quote.Items[0].Quote.Pricing.ReferenceImages != 1 || !quote.Items[0].Quote.Pricing.HasMask || !quote.Items[0].Quote.Pricing.TransparentBackground || quote.Items[0].Quote.MaskNodeID != "mask" {
		t.Fatalf("advanced batch quote: %+v %v", quote, err)
	}
	references := model.TeamMediaReferences{Images: []model.TeamMediaReference{{StorageKey: keys["source"]}}, Mask: &model.TeamMediaReference{StorageKey: keys["mask"]}}
	if quote.Items[0].Quote.Pricing.MediaReferenceSnapshot != references.Snapshot() || quote.Items[0].Quote.Pricing.ImageReferenceSnapshot != model.TeamImageReferenceSnapshot([]string{keys["source"]}) {
		t.Fatal("quote did not preserve reference and mask identities")
	}
	request := GenerationBatchRequest{OperationID: "advanced-operation", CanvasID: quote.CanvasID, CanvasRevision: quote.CanvasRevision, Items: []GenerationBatchItem{{NodeID: "target", Count: 2, ConfigRevision: quote.Items[0].Quote.ConfigRevision, RateRevision: quote.Items[0].Quote.Pricing.RateRevision}}}
	if err := db.Create(&model.SystemSetting{Key: "fixture_fail_second_advanced_charge", ValueJSON: "on"}).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Exec(`CREATE TRIGGER fixture_fail_advanced_charge BEFORE INSERT ON dxtv_team_generation_charges WHEN (SELECT value_json FROM system_settings WHERE key = 'fixture_fail_second_advanced_charge') = 'on' AND (SELECT COUNT(*) FROM dxtv_team_generation_charges) >= 1 BEGIN SELECT RAISE(ABORT, 'fixture failure'); END`).Error; err != nil {
		t.Fatal(err)
	}
	if _, err := generation.SubmitBatch(token, request); err == nil {
		t.Fatal("injected second charge failure was accepted")
	}
	assertState(100, 0, 0, 0)
	if current, err := workspace.CanvasRevision(token, "advanced-batch"); err != nil || current != revision {
		t.Fatalf("failed batch changed canvas revision: %d %v", current, err)
	}
	if err := db.Model(&model.SystemSetting{}).Where("key = ?", "fixture_fail_second_advanced_charge").Update("value_json", "off").Error; err != nil {
		t.Fatal(err)
	}
	result, err := generation.SubmitBatch(token, request)
	if err != nil || result.Replayed || result.Points != 40 || len(result.Charges) != 2 {
		t.Fatalf("advanced batch submit: %+v %v", result, err)
	}
	assertState(60, 2, 2, 1)
	nodeIDs, taskIDs := map[string]bool{}, map[string]bool{}
	for _, charge := range result.Charges {
		if charge.Points != 20 || charge.APICostMicros != 1100000 || charge.Status != "reserved" || !charge.HasMask || !charge.TransparentBackground || charge.MediaReferenceSnapshot != references.Snapshot() || charge.ImageReferenceSnapshot != model.TeamImageReferenceSnapshot([]string{keys["source"]}) || nodeIDs[charge.NodeID] || taskIDs[charge.TaskID] {
			t.Fatalf("advanced charge did not preserve pricing and identity: %+v", charge)
		}
		nodeIDs[charge.NodeID], taskIDs[charge.TaskID] = true, true
	}
	raw, err := workspace.Canvas(token, "advanced-batch")
	if err != nil {
		t.Fatal(err)
	}
	var saved struct {
		Nodes []struct {
			ID       string `json:"id"`
			Metadata struct {
				Mask        string `json:"imageMaskNodeId"`
				Transparent string `json:"transparentBackground"`
			} `json:"metadata"`
		} `json:"nodes"`
		Connections []struct {
			ID   string `json:"id"`
			From string `json:"fromNodeId"`
			To   string `json:"toNodeId"`
		} `json:"connections"`
	}
	if err := json.Unmarshal(raw, &saved); err != nil {
		t.Fatal(err)
	}
	matched := map[string]bool{}
	for _, node := range saved.Nodes {
		if nodeIDs[node.ID] {
			if node.Metadata.Mask != "mask" || node.Metadata.Transparent != "true" {
				t.Fatalf("batch node lost advanced options: %+v", node)
			}
			matched[node.ID] = true
		}
	}
	if len(saved.Nodes) != 4 || len(matched) != 2 {
		t.Fatalf("batch did not create exactly two target nodes: nodes=%d matched=%d", len(saved.Nodes), len(matched))
	}
	edges := map[string]int{}
	for _, edge := range saved.Connections {
		if nodeIDs[edge.To] && edge.From == "source" {
			edges[edge.To]++
		}
	}
	if len(saved.Connections) != 2 || len(edges) != 2 {
		t.Fatalf("batch lost source connections: %+v", saved.Connections)
	}
	for id := range nodeIDs {
		if edges[id] != 1 {
			t.Fatalf("target %s did not preserve one source reference", id)
		}
	}
	replay, err := generation.SubmitBatch(token, request)
	if err != nil || !replay.Replayed || replay.Points != 40 || len(replay.Charges) != 2 {
		t.Fatalf("advanced batch replay: %+v %v", replay, err)
	}
	for i := range replay.Charges {
		if replay.Charges[i].ID != result.Charges[i].ID || replay.Charges[i].TaskID != result.Charges[i].TaskID || replay.Charges[i].NodeID != result.Charges[i].NodeID {
			t.Fatal("batch replay created different resources")
		}
	}
	assertState(60, 2, 2, 1)
	afterReplay, err := workspace.Canvas(token, "advanced-batch")
	if err != nil {
		t.Fatal(err)
	}
	var replayDoc struct {
		Nodes       []json.RawMessage `json:"nodes"`
		Connections []json.RawMessage `json:"connections"`
	}
	if err := json.Unmarshal(afterReplay, &replayDoc); err != nil || len(replayDoc.Nodes) != 4 || len(replayDoc.Connections) != 2 {
		t.Fatalf("replay changed canvas: %v", err)
	}
	cancelled, err := generation.Cancel(context.Background(), token, result.Charges[0].TaskID)
	if err != nil || cancelled.Charge.Status != "refunded" || cancelled.Task != model.TaskStatusCancelled {
		t.Fatalf("cancel one advanced item: %+v %v", cancelled, err)
	}
	other, err := generation.Status(token, result.Charges[1].ID)
	if err != nil || other.Charge.Status != "reserved" || other.Task == model.TaskStatusCancelled {
		t.Fatalf("cancellation changed other item: %+v %v", other, err)
	}
	assertState(80, 2, 2, 1)
}

func TestGenerationBatchCopiesReferencesAndRejectsUnsafeNodes(t *testing.T) {
	document := map[string]any{
		"nodes":       []any{map[string]any{"id": "output", "type": "image", "title": "图片", "position": map[string]any{"x": float64(10), "y": float64(20)}, "metadata": map[string]any{"model": "fixture::image", "prompt": "scene", "count": "1", "teamGenerationPromptInput": "@文本1", "teamGenerationCompiledPrompt": "scene", "imageMaskNodeId": "mask", "transparentBackground": "true"}}},
		"connections": []any{map[string]any{"id": "reference", "fromNodeId": "source", "toNodeId": "output"}},
	}
	ids, err := generationBatchNodes(document, []GenerationBatchItem{{NodeID: "output", Count: 3}})
	if err != nil || len(ids) != 1 || len(ids[0]) != 3 {
		t.Fatalf("clone nodes: %v %v", ids, err)
	}
	nodes, edges := document["nodes"].([]any), document["connections"].([]any)
	if len(nodes) != 3 || len(edges) != 3 {
		t.Fatalf("missing copies: nodes=%d edges=%d", len(nodes), len(edges))
	}
	for index := 1; index < 3; index++ {
		node := nodes[index].(map[string]any)
		metadata := node["metadata"].(map[string]any)
		edge := edges[index].(map[string]any)
		if node["id"] != ids[0][index] || metadata["imageMaskNodeId"] != "mask" || metadata["transparentBackground"] != "true" || metadata["teamGenerationPromptInput"] != "@文本1" || metadata["teamGenerationCompiledPrompt"] != "scene" || edge["fromNodeId"] != "source" || edge["toNodeId"] != ids[0][index] || edge["id"] == "reference" {
			t.Fatalf("cloned reference changed: node=%v edge=%v", node, edge)
		}
	}
	metadata := nodes[0].(map[string]any)["metadata"].(map[string]any)
	metadata["taskId"] = "existing-task"
	if _, err := generationBatchNodes(document, []GenerationBatchItem{{NodeID: "output", Count: 2}}); !errors.Is(err, ErrGenerationMode) {
		t.Fatalf("active task could be cloned: %v", err)
	}
}

func TestGenerationBatchDeliversEachPricedResult(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
	requests := make(chan map[string]any, 6)
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodPost || r.URL.Path != "/v1/images/generations" {
			http.NotFound(w, r)
			return
		}
		var body map[string]any
		if json.NewDecoder(r.Body).Decode(&body) != nil {
			w.WriteHeader(http.StatusBadRequest)
			return
		}
		requests <- body
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{"data":[{"b64_json":"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/a90AAAAASUVORK5CYII="}]}`))
	}))
	t.Cleanup(upstream.Close)
	s, db, group, owner := fixture(t)
	_, invitation, err := s.Invite(group.ID, owner, RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, token, err := s.Join(invitation, "batch-worker", "编辑", "a-secure-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	service := app.NewLocal(repository.New(db), t.TempDir())
	t.Cleanup(func() { _ = service.Close() })
	config, _ := json.Marshal(map[string]any{"imageModel": "fixture::image", "channels": []any{map[string]any{"id": "fixture", "enabled": true, "baseUrl": upstream.URL + "/v1", "apiKey": "fixture", "models": []string{"image"}, "modelProfiles": []any{map[string]any{"model": "image", "capability": "image", "protocol": "openai-image"}}}}})
	if err := service.SaveLocalModelConfig(config); err != nil {
		t.Fatal(err)
	}
	workspace := NewCanvasWorkspace(db, service.CanvasService(), service.ResourceService(), service)
	document := json.RawMessage(`{"id":"worker-batch","revision":0,"title":"批量","nodes":[{"id":"first","type":"image","title":"一","position":{"x":0,"y":0},"metadata":{"model":"fixture::image","prompt":"first scene","size":"1024x1024","quality":"standard","count":"1"}},{"id":"second","type":"image","title":"二","position":{"x":0,"y":300},"metadata":{"model":"fixture::image","prompt":"second scene","size":"1024x1024","quality":"standard","count":"1"}}],"connections":[]}`)
	if _, err := workspace.CreateCanvas(token, document); err != nil {
		t.Fatal(err)
	}
	if _, err := points.New(db).SaveImageRates(0, []points.ImageRate{{ModelKey: "fixture::image", Size: "1024x1024", Quality: "standard", PointsPerImage: 8, APICostMicros: 400000}}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, _, err := s.GrantPoints(group.ID, owner, "worker-fund", 100, ""); err != nil {
		t.Fatal(err)
	}
	generation := NewGeneration(db, service, service.TaskService())
	quote, err := generation.QuoteBatch(token, "worker-batch", []GenerationBatchItem{{NodeID: "first", Count: 2}, {NodeID: "second", Count: 1}})
	if err != nil {
		t.Fatal(err)
	}
	request := GenerationBatchRequest{OperationID: "batch-delivery", CanvasID: quote.CanvasID, CanvasRevision: quote.CanvasRevision}
	for _, item := range quote.Items {
		request.Items = append(request.Items, GenerationBatchItem{NodeID: item.Quote.NodeID, Count: item.Count, ConfigRevision: item.Quote.ConfigRevision, RateRevision: item.Quote.Pricing.RateRevision})
	}
	result, err := generation.SubmitBatch(token, request)
	if err != nil || len(result.Charges) != 3 {
		t.Fatalf("submit delivery batch: %+v %v", result, err)
	}
	taskByNode := make(map[string]string, len(result.Charges))
	for _, charge := range result.Charges {
		taskByNode[charge.NodeID] = charge.TaskID
	}
	if len(taskByNode) != len(result.Charges) {
		t.Fatalf("multiple tasks target the same output node: %v", taskByNode)
	}
	service.StartWorker()
	t.Cleanup(func() {
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		_ = service.StopWorker(ctx)
	})
	deadline := time.Now().Add(25 * time.Second)
	for {
		ready := 0
		for _, charge := range result.Charges {
			status, err := generation.Status(token, charge.ID)
			if err != nil {
				t.Fatal(err)
			}
			if status.Task == model.TaskStatusFailed || status.Task == model.TaskStatusCancelled {
				t.Fatalf("batch task failed: %+v", status)
			}
			if status.Task == model.TaskStatusSucceeded && status.Charge.Status == "settled" && status.Outcome != nil && status.Outcome.Phase == "ready" {
				ready++
			}
		}
		if ready == len(result.Charges) {
			break
		}
		if time.Now().After(deadline) {
			t.Fatalf("only %d batch results became ready", ready)
		}
		time.Sleep(100 * time.Millisecond)
	}
	prompts := map[string]int{}
	for range 3 {
		select {
		case body := <-requests:
			if body["model"] != "image" || body["size"] != "1024x1024" || body["quality"] != "standard" || body["n"] != float64(1) {
				t.Fatalf("upstream request differs from pricing: %+v", body)
			}
			prompt, _ := body["prompt"].(string)
			prompts[prompt]++
		default:
			t.Fatal("a batch task did not reach the fixture provider")
		}
	}
	if prompts["first scene"] != 2 || prompts["second scene"] != 1 || len(requests) != 0 {
		t.Fatalf("wrong batch requests: %v extra=%d", prompts, len(requests))
	}
	type savedCanvas struct {
		Nodes []struct {
			ID       string `json:"id"`
			Metadata struct {
				TaskID     string `json:"taskId"`
				StorageKey string `json:"storageKey"`
			} `json:"metadata"`
		} `json:"nodes"`
	}
	// The result can be ready before the worker commits its canvas binding.
	for {
		raw, err := workspace.Canvas(token, "worker-batch")
		if err != nil {
			t.Fatal(err)
		}
		var saved savedCanvas
		if err := json.Unmarshal(raw, &saved); err != nil || len(saved.Nodes) != len(taskByNode) {
			t.Fatalf("missing batch output nodes: %s (%v)", raw, err)
		}
		boundNodes := make(map[string]bool, len(saved.Nodes))
		for _, node := range saved.Nodes {
			if expected := taskByNode[node.ID]; expected == "" || node.Metadata.TaskID != expected {
				t.Fatalf("batch output is associated with the wrong task: %+v", node)
			}
			if id, ok := strings.CutPrefix(node.Metadata.StorageKey, "resource:"); ok && id != "" {
				boundNodes[node.ID] = true
			}
		}
		if len(boundNodes) == len(taskByNode) {
			break
		}
		if time.Now().After(deadline) {
			t.Fatalf("only %d of %d batch outputs were bound to the canvas: %s", len(boundNodes), len(taskByNode), raw)
		}
		time.Sleep(100 * time.Millisecond)
	}
	account, err := s.PointAccount(group.ID, owner)
	if err != nil || account.Account.Balance != 76 {
		t.Fatalf("settled batch balance: %+v %v", account.Account, err)
	}
}
