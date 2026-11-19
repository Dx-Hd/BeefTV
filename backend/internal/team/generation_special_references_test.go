package team

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/referencestorage"
	"infinite-canvas/backend/internal/repository"
)

func TestTeamGenerationConversionFingerprintMatchesBrowser(t *testing.T) {
	source := map[string]any{"id": "源😀", "metadata": map[string]any{"storageKey": "resource:source", "content": "/api/team/resources/source/file", "mimeType": "image/png", "bytes": float64(42), "naturalWidth": float64(8), "naturalHeight": float64(9)}}
	if fingerprint, ok := conversionSourceFingerprint(source); !ok || fingerprint != "v1-3cae9fff" {
		t.Fatalf("browser fingerprint mismatch: %q %t", fingerprint, ok)
	}
	source["metadata"].(map[string]any)["content"] = strings.Repeat("😀", 1100)
	if fingerprint, ok := conversionSourceFingerprint(source); !ok || fingerprint != "v1-988eaeed" {
		t.Fatalf("long browser fingerprint mismatch: %q %t", fingerprint, ok)
	}
}

func TestTeamGenerationSpecialReferencesValidateAuthority(t *testing.T) {
	f := newCanvasCopyFixture(t)
	for _, resource := range []model.Resource{
		{ID: "source", UserID: f.teamID, Kind: "image", Status: model.ResourceStatusReady, MimeType: "image/png"},
		{ID: "converted", UserID: f.teamID, Kind: "image", Status: model.ResourceStatusReady, MimeType: "image/png"},
		{ID: "render", UserID: f.teamID, Kind: "image", Status: model.ResourceStatusReady, MimeType: "image/png"},
		{ID: "pending", UserID: f.teamID, Kind: "image", Status: model.ResourceStatusPending, MimeType: "image/png"},
		{ID: "foreign", UserID: "other-team", Kind: "image", Status: model.ResourceStatusReady, MimeType: "image/png"},
	} {
		if err := f.db.Create(&resource).Error; err != nil {
			t.Fatal(err)
		}
	}
	drawing := model.CanvasDrawing{UserID: f.teamID, CanvasID: "canvas", DrawingID: "sketch", Engine: "excalidraw", Revision: 2, ShapeCount: 1, PageCount: 1, RenderResourceID: "render", RenderPageID: "page", RenderWidth: 8, RenderHeight: 8, RenderMimeType: "image/png", RenderBackground: "white", RenderStorageKey: "resource:render"}
	if err := f.db.Create(&drawing).Error; err != nil {
		t.Fatal(err)
	}
	source := map[string]any{"id": "source-node", "type": "image", "metadata": map[string]any{"storageKey": "resource:source", "mimeType": "image/png"}}
	fingerprint, _ := conversionSourceFingerprint(source)
	base := map[string]any{
		"nodes":       []any{source, map[string]any{"id": "draw", "type": "drawing", "metadata": map[string]any{"drawingId": "sketch", "drawingRevision": float64(2), "drawingShapeCount": float64(1), "drawingPageCount": float64(1)}}, map[string]any{"id": "convert", "type": "media-conversion", "metadata": map[string]any{"storageKey": "resource:converted", "mediaConversion": map[string]any{"status": "completed", "outputKind": "image", "sourceNodeId": "source-node", "sourceFingerprint": fingerprint, "resultStorageKey": "resource:converted"}}}},
		"connections": []any{map[string]any{"fromNodeId": "source-node", "toNodeId": "convert"}, map[string]any{"fromNodeId": "convert", "toNodeId": "target"}, map[string]any{"fromNodeId": "draw", "toNodeId": "target"}},
	}
	clone := func() map[string]any {
		raw, _ := json.Marshal(base)
		var value map[string]any
		_ = json.Unmarshal(raw, &value)
		return value
	}
	metadata := func(doc map[string]any, index int) map[string]any {
		return doc["nodes"].([]any)[index].(map[string]any)["metadata"].(map[string]any)
	}
	cases := map[string]func(map[string]any){
		"old drawing revision": func(doc map[string]any) { metadata(doc, 1)["drawingRevision"] = float64(1) },
		"conflicted drawing":   func(doc map[string]any) { metadata(doc, 1)["generationErrorCode"] = "canvas_conflict" },
		"foreign conversion result": func(doc map[string]any) {
			m := metadata(doc, 2)
			m["storageKey"] = "resource:foreign"
			m["mediaConversion"].(map[string]any)["resultStorageKey"] = "resource:foreign"
		},
		"pending conversion result": func(doc map[string]any) {
			m := metadata(doc, 2)
			m["storageKey"] = "resource:pending"
			m["mediaConversion"].(map[string]any)["resultStorageKey"] = "resource:pending"
		},
		"different result": func(doc map[string]any) { metadata(doc, 2)["storageKey"] = "resource:source" },
		"stale source":     func(doc map[string]any) { metadata(doc, 0)["mimeType"] = "image/jpeg" },
		"foreign source": func(doc map[string]any) {
			metadata(doc, 0)["storageKey"] = "resource:foreign"
			source := doc["nodes"].([]any)[0].(map[string]any)
			fingerprint, _ := conversionSourceFingerprint(source)
			metadata(doc, 2)["mediaConversion"].(map[string]any)["sourceFingerprint"] = fingerprint
		},
		"unfinished conversion": func(doc map[string]any) {
			metadata(doc, 2)["mediaConversion"].(map[string]any)["status"] = "processing"
		},
		"video output": func(doc map[string]any) { metadata(doc, 2)["mediaConversion"].(map[string]any)["outputKind"] = "video" },
		"multiple sources": func(doc map[string]any) {
			doc["connections"] = append(doc["connections"].([]any), map[string]any{"fromNodeId": "draw", "toNodeId": "convert"})
		},
	}
	for name, mutate := range cases {
		t.Run(name, func(t *testing.T) {
			doc := clone()
			mutate(doc)
			if _, err := specialGenerationReferences(f.db, f.teamID, "canvas", doc, []string{"convert", "draw"}); !errors.Is(err, ErrGenerationMode) {
				t.Fatalf("invalid reference accepted: %v", err)
			}
		})
	}
	if _, err := specialGenerationReferences(f.db, f.teamID, "other-canvas", base, []string{"draw"}); !errors.Is(err, ErrGenerationMode) {
		t.Fatalf("drawing from another canvas accepted: %v", err)
	}
	if _, err := specialGenerationReferences(f.db, "other-team", "canvas", base, []string{"draw", "convert"}); !errors.Is(err, ErrGenerationMode) {
		t.Fatalf("foreign team references accepted: %v", err)
	}
	resolved, err := specialGenerationReferences(f.db, f.teamID, "canvas", base, []string{"draw", "convert"})
	if err != nil || resolved["draw"] != "resource:render" || resolved["convert"] != "resource:converted" {
		t.Fatalf("valid reference rejected: %v %v", resolved, err)
	}
	counts, err := generationReferenceCounts(base, []string{"draw", "convert"})
	if err != nil || counts != [3]int{2, 0, 0} {
		t.Fatalf("incorrect reference counts: %v %v", counts, err)
	}
	ordered, err := orderedMediaReferences(f.db, f.teamID, base, "target", []string{"draw", "convert"}, points.Quote{AllowImageReferences: true}, resolved)
	if err != nil || strings.Join(ordered, ",") != "convert,draw" {
		t.Fatalf("reference IDs or order changed: %v %v", ordered, err)
	}
	if _, err := orderedMediaReferences(f.db, f.teamID, base, "target", []string{"draw", "convert"}, points.Quote{}, resolved); !errors.Is(err, ErrGenerationImages) {
		t.Fatalf("unpriced image references accepted: %v", err)
	}
}

func TestTeamGenerationSpecialReferencesFrozenAtSend(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
	files := map[string][]byte{}
	var filesMu sync.Mutex
	requests := make(chan map[string]any, 1)
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch {
		case r.Method == http.MethodPut && strings.HasPrefix(r.URL.Path, "/fixture/beeftv/references/"):
			body, err := io.ReadAll(r.Body)
			if err != nil {
				w.WriteHeader(http.StatusBadRequest)
				return
			}
			filesMu.Lock()
			files[strings.TrimPrefix(r.URL.Path, "/fixture")] = body
			filesMu.Unlock()
		case r.Method == http.MethodGet && strings.HasPrefix(r.URL.Path, "/beeftv/references/"):
			filesMu.Lock()
			body, ok := files[r.URL.Path]
			filesMu.Unlock()
			if !ok {
				http.NotFound(w, r)
				return
			}
			_, _ = w.Write(body)
		case r.Method == http.MethodPost && r.URL.Path == "/v1/video/generations":
			var request map[string]any
			if json.NewDecoder(r.Body).Decode(&request) != nil {
				w.WriteHeader(http.StatusBadRequest)
				return
			}
			requests <- request
			w.Header().Set("Content-Type", "application/json")
			w.WriteHeader(http.StatusBadRequest)
			_, _ = w.Write([]byte(`{"error":{"code":"fixture_rejected","message":"fixture only"}}`))
		default:
			http.NotFound(w, r)
		}
	}))
	t.Cleanup(upstream.Close)
	members, db, group, owner := fixture(t)
	_, invite, err := members.Invite(group.ID, owner, RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, token, err := members.Join(invite, "special-worker", "编辑", "a-secure-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	dir := t.TempDir()
	if _, err := referencestorage.Save(dir, referencestorage.Config{Enabled: true, Endpoint: upstream.URL, Bucket: "fixture", Region: "auto", AccessKeyID: "fixture", SecretAccessKey: "fixture", PublicBaseURL: upstream.URL}); err != nil {
		t.Fatal(err)
	}
	service := app.NewLocal(repository.New(db), dir)
	t.Cleanup(func() { _ = service.Close() })
	config, _ := json.Marshal(map[string]any{"videoModel": "fixture::video", "channels": []any{map[string]any{"id": "fixture", "enabled": true, "baseUrl": upstream.URL + "/v1", "apiKey": "fixture", "models": []string{"video"}, "modelProfiles": []any{map[string]any{"model": "video", "capability": "video", "protocol": "newapi-channel-2"}}}}})
	if err := service.SaveLocalModelConfig(config); err != nil {
		t.Fatal(err)
	}
	picture, err := base64.StdEncoding.DecodeString("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/a90AAAAASUVORK5CYII=")
	if err != nil {
		t.Fatal(err)
	}
	data := make([][]byte, 4)
	ids := make([]string, 4)
	for index := range data {
		data[index] = append(append([]byte{}, picture...), byte(index))
		resource, err := service.ResourceService().UploadLocalFile(group.ID, fmt.Sprintf("fixture-%d.png", index), int64(len(data[index])), "image", 1, 1, 0, bytes.NewReader(data[index]))
		if err != nil {
			t.Fatal(err)
		}
		ids[index] = resource.ID
	}
	workspace := NewCanvasWorkspace(db, service.CanvasService(), service.ResourceService(), service)
	asset, _ := json.Marshal(map[string]any{"id": "source-asset", "kind": "image", "title": "source", "coverUrl": "", "tags": []string{}, "data": map[string]any{"storageKey": "resource:" + ids[0], "width": 1, "height": 1, "bytes": len(data[0]), "mimeType": "image/png"}})
	if _, err := workspace.CreateAsset(token, asset); err != nil {
		t.Fatal(err)
	}
	source := map[string]any{"id": "source-node", "type": "image", "metadata": map[string]any{"status": "success", "assetId": "source-asset", "storageKey": "resource:" + ids[0]}}
	fingerprint, _ := conversionSourceFingerprint(source)
	document := map[string]any{"id": "worker-special", "revision": 0, "title": "fixture", "nodes": []any{source, map[string]any{"id": "draw", "type": "drawing", "metadata": map[string]any{"drawingId": "sketch", "drawingRevision": 1, "drawingShapeCount": 1, "drawingPageCount": 1}}, map[string]any{"id": "convert", "type": "media-conversion", "metadata": map[string]any{"storageKey": "resource:" + ids[1], "mediaConversion": map[string]any{"status": "completed", "outputKind": "image", "sourceNodeId": "source-node", "sourceFingerprint": fingerprint, "resultStorageKey": "resource:" + ids[1]}}}, map[string]any{"id": "target", "type": "video", "metadata": map[string]any{"model": "fixture::video", "prompt": "fixture scene", "seconds": "15", "vquality": "720p", "generateAudio": false}}}, "connections": []any{map[string]any{"id": "source-edge", "fromNodeId": "source-node", "toNodeId": "convert"}, map[string]any{"id": "conversion-edge", "fromNodeId": "convert", "toNodeId": "target"}, map[string]any{"id": "draw-edge", "fromNodeId": "draw", "toNodeId": "target"}}}
	raw, _ := json.Marshal(document)
	if _, err := workspace.CreateCanvas(token, raw); err != nil {
		t.Fatal(err)
	}
	save := func(revision int, render string) {
		t.Helper()
		payload, _ := json.Marshal(map[string]any{"drawingId": "sketch", "engine": "excalidraw", "revision": revision, "snapshot": map[string]any{"elements": []any{map[string]any{"id": "shape"}}}, "shapeCount": 1, "pageCount": 1, "render": map[string]any{"resourceId": render, "storageKey": "resource:" + render, "pageId": "page", "width": 1, "height": 1, "mimeType": "image/png", "background": "white"}})
		if _, err := workspace.SaveDrawing(token, "worker-special", "sketch", payload); err != nil {
			t.Fatal(err)
		}
	}
	save(0, ids[2])
	if _, err := points.New(db).Save(0, []points.Rate{{ModelKey: "fixture::video", Resolution: "720p", PointsPerSecond: 27, APICostMicros: 550000, AllowImageReferences: true}}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, _, err := members.GrantPoints(group.ID, owner, "worker-fund", 500, ""); err != nil {
		t.Fatal(err)
	}
	generation := NewGeneration(db, service, service.TaskService())
	quote, err := generation.Quote(token, "worker-special", "target")
	if err != nil {
		t.Fatal(err)
	}
	charge, _, err := generation.Submit(token, GenerationRequest{OperationID: "worker-submit", CanvasID: quote.CanvasID, NodeID: quote.NodeID, CanvasRevision: quote.CanvasRevision, ConfigRevision: quote.ConfigRevision, RateRevision: quote.Pricing.RateRevision})
	if err != nil {
		t.Fatal(err)
	}
	save(1, ids[3])
	service.StartWorker()
	t.Cleanup(func() {
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		_ = service.StopWorker(ctx)
	})
	select {
	case request := <-requests:
		images, ok := request["image_urls"].([]any)
		if !ok || len(images) != 2 {
			t.Fatalf("incorrect wire references: %v", request["image_urls"])
		}
		for index, expected := range [][]byte{data[1], data[2]} {
			digest := sha256.Sum256(expected)
			path := fmt.Sprintf("/beeftv/references/%x", digest)
			if images[index] != upstream.URL+path {
				t.Fatalf("wire reference %d changed: %v", index, images[index])
			}
			filesMu.Lock()
			actual := append([]byte(nil), files[path]...)
			filesMu.Unlock()
			if !bytes.Equal(actual, expected) {
				t.Fatalf("wire reference %d has different content", index)
			}
		}
	case <-time.After(12 * time.Second):
		var task model.Task
		_ = db.First(&task, "id = ?", charge.TaskID).Error
		t.Fatalf("fixture worker did not send: status=%s stage=%s error=%s", task.Status, task.Stage, task.Error)
	}
}

func TestTeamGenerationSpecialReferencesQuoteAndSubmit(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	storage := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		t.Error("unexpected storage request")
		w.WriteHeader(http.StatusInternalServerError)
	}))
	t.Cleanup(storage.Close)
	members, db, group, owner := fixture(t)
	_, invite, err := members.Invite(group.ID, owner, RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, token, err := members.Join(invite, "special-editor", "编辑", "a-secure-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	dir := t.TempDir()
	if _, err := referencestorage.Save(dir, referencestorage.Config{Enabled: true, Endpoint: storage.URL, Bucket: "fixture", Region: "auto", AccessKeyID: "fixture", SecretAccessKey: "fixture", PublicBaseURL: storage.URL}); err != nil {
		t.Fatal(err)
	}
	service := app.NewLocal(repository.New(db), dir)
	t.Cleanup(func() { _ = service.Close() })
	if err := service.SaveLocalModelConfig([]byte(`{"videoModel":"fixture::video","channels":[{"id":"fixture","enabled":true,"baseUrl":"https://example.invalid/v1","apiKey":"test-only","models":["video"],"modelProfiles":[{"model":"video","capability":"video","protocol":"newapi-channel-2"}]}]}`)); err != nil {
		t.Fatal(err)
	}
	for _, id := range []string{"source", "converted", "render"} {
		if err := db.Create(&model.Resource{ID: id, UserID: group.ID, Kind: "image", Status: model.ResourceStatusReady, MimeType: "image/png", Width: 8, Height: 8}).Error; err != nil {
			t.Fatal(err)
		}
	}
	workspace := NewCanvasWorkspace(db, service.CanvasService(), service.ResourceService(), service)
	asset := json.RawMessage(`{"id":"source-asset","kind":"image","title":"source","coverUrl":"","tags":[],"data":{"storageKey":"resource:source","width":8,"height":8,"bytes":1,"mimeType":"image/png"}}`)
	if _, err := workspace.CreateAsset(token, asset); err != nil {
		t.Fatal(err)
	}
	source := map[string]any{"id": "source-node", "type": "image", "metadata": map[string]any{"status": "success", "assetId": "source-asset", "storageKey": "resource:source"}}
	fingerprint, _ := conversionSourceFingerprint(source)
	create := func(canvasID, drawingID string) {
		t.Helper()
		document := map[string]any{"id": canvasID, "revision": 0, "title": "fixture", "nodes": []any{source, map[string]any{"id": "draw", "type": "drawing", "metadata": map[string]any{"drawingId": drawingID, "drawingRevision": 1, "drawingShapeCount": 1, "drawingPageCount": 1}}, map[string]any{"id": "convert", "type": "media-conversion", "metadata": map[string]any{"storageKey": "resource:converted", "mediaConversion": map[string]any{"status": "completed", "outputKind": "image", "sourceNodeId": "source-node", "sourceFingerprint": fingerprint, "resultStorageKey": "resource:converted"}}}, map[string]any{"id": "target", "type": "video", "metadata": map[string]any{"model": "fixture::video", "prompt": "fixture scene", "seconds": "15", "vquality": "720p", "generateAudio": false}}}, "connections": []any{map[string]any{"id": "source-edge", "fromNodeId": "source-node", "toNodeId": "convert"}, map[string]any{"id": "conversion-edge", "fromNodeId": "convert", "toNodeId": "target"}, map[string]any{"id": "draw-edge", "fromNodeId": "draw", "toNodeId": "target"}}}
		raw, _ := json.Marshal(document)
		if _, err := workspace.CreateCanvas(token, raw); err != nil {
			t.Fatal(err)
		}
		payload, _ := json.Marshal(map[string]any{"drawingId": drawingID, "engine": "excalidraw", "revision": 0, "snapshot": map[string]any{"elements": []any{map[string]any{"id": "shape"}}}, "shapeCount": 1, "pageCount": 1, "render": map[string]any{"resourceId": "render", "storageKey": "resource:render", "pageId": "page", "width": 8, "height": 8, "mimeType": "image/png", "background": "white"}})
		if _, err := workspace.SaveDrawing(token, canvasID, drawingID, payload); err != nil {
			t.Fatal(err)
		}
	}
	create("special-canvas", "special-sketch")
	create("changed-canvas", "changed-sketch")
	create("changed-document", "document-sketch")
	if _, err := points.New(db).Save(0, []points.Rate{{ModelKey: "fixture::video", Resolution: "720p", PointsPerSecond: 27, AllowImageReferences: true}}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, _, err := members.GrantPoints(group.ID, owner, "special-fund", 1000, ""); err != nil {
		t.Fatal(err)
	}
	generation := NewGeneration(db, service, service.TaskService())
	quote, err := generation.Quote(token, "special-canvas", "target")
	if err != nil || quote.Pricing.ReferenceImages != 2 || strings.Join(quote.ReferenceNodeIDs, ",") != "convert,draw" {
		t.Fatalf("quote mismatch: %+v %v", quote, err)
	}
	request := GenerationRequest{OperationID: "special-submit", CanvasID: quote.CanvasID, NodeID: quote.NodeID, CanvasRevision: quote.CanvasRevision, ConfigRevision: quote.ConfigRevision, RateRevision: quote.Pricing.RateRevision}
	charge, _, err := generation.Submit(token, request)
	if err != nil || charge.MediaReferenceSnapshot != quote.Pricing.MediaReferenceSnapshot {
		t.Fatalf("submit mismatch: %+v %v", charge, err)
	}
	var task model.Task
	if err := db.First(&task, "id = ?", charge.TaskID).Error; err != nil {
		t.Fatal(err)
	}
	var admitted struct {
		Images []struct {
			ID         string `json:"id"`
			StorageKey string `json:"storageKey"`
		} `json:"referenceImages"`
	}
	if err := json.Unmarshal([]byte(task.InputJSON), &admitted); err != nil || len(admitted.Images) != 2 || admitted.Images[0].ID != "convert" || admitted.Images[0].StorageKey != "resource:converted" || admitted.Images[1].ID != "draw" || admitted.Images[1].StorageKey != "resource:render" {
		t.Fatalf("submitted references differ: %+v %v", admitted, err)
	}
	changedQuote, err := generation.Quote(token, "changed-canvas", "target")
	if err != nil {
		t.Fatal(err)
	}
	changed := json.RawMessage(`{"drawingId":"changed-sketch","engine":"excalidraw","revision":1,"snapshot":{"elements":[{"id":"changed"}]},"shapeCount":1,"pageCount":1}`)
	if _, err := workspace.SaveDrawing(token, "changed-canvas", "changed-sketch", changed); err != nil {
		t.Fatal(err)
	}
	stale := GenerationRequest{OperationID: "changed-submit", CanvasID: changedQuote.CanvasID, NodeID: changedQuote.NodeID, CanvasRevision: changedQuote.CanvasRevision, ConfigRevision: changedQuote.ConfigRevision, RateRevision: changedQuote.Pricing.RateRevision}
	if _, _, err := generation.Submit(token, stale); err == nil {
		t.Fatal("changed drawing accepted after quote")
	}
	var count int64
	if err := db.Model(&model.TeamGenerationCharge{}).Where("operation_id = ?", stale.OperationID).Count(&count).Error; err != nil || count != 0 {
		t.Fatalf("stale quote created charge: %d %v", count, err)
	}
	documentQuote, err := generation.Quote(token, "changed-document", "target")
	if err != nil {
		t.Fatal(err)
	}
	if _, _, err := workspace.CommitCanvas(token, "changed-document", documentQuote.CanvasRevision, json.RawMessage(`{"title":"changed"}`)); err != nil {
		t.Fatal(err)
	}
	documentRequest := GenerationRequest{OperationID: "changed-document-submit", CanvasID: documentQuote.CanvasID, NodeID: documentQuote.NodeID, CanvasRevision: documentQuote.CanvasRevision, ConfigRevision: documentQuote.ConfigRevision, RateRevision: documentQuote.Pricing.RateRevision}
	if _, _, err := generation.Submit(token, documentRequest); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("changed canvas accepted after quote: %v", err)
	}
}
