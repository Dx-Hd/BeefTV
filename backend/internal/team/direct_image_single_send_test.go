package team

import (
	"bytes"
	"context"
	"encoding/base64"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"sync/atomic"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/repository"
)

func TestDirectSingleImageCancelDoesNotRefundWhileUpstreamProcesses(t *testing.T) {
	for _, edit := range []bool{false, true} {
		name, path := "generate", "/v1/images/generations"
		if edit {
			name, path = "edit", "/v1/images/edits"
		}
		t.Run(name, func(t *testing.T) {
			t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
			pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
			if err != nil {
				t.Fatal(err)
			}
			t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
			entered, release := make(chan struct{}), make(chan struct{})
			var posts atomic.Int32
			upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				if r.Method != http.MethodPost || r.URL.Path != path {
					http.NotFound(w, r)
					return
				}
				_, _ = io.Copy(io.Discard, r.Body)
				if posts.Add(1) == 1 {
					close(entered)
				}
				<-release
				w.Header().Set("Content-Type", "application/json")
				_, _ = w.Write([]byte(`{"data":[{"b64_json":"YQ=="}]}`))
			}))
			t.Cleanup(upstream.Close)
			defer close(release)
			teams, db, group, owner := fixture(t)
			_, invite, err := teams.Invite(group.ID, owner, RoleEditor, time.Now().Add(time.Hour))
			if err != nil {
				t.Fatal(err)
			}
			_, token, err := teams.Join(invite, "image-worker", "fixture", "a-secure-passphrase")
			if err != nil {
				t.Fatal(err)
			}
			svc := app.NewLocal(repository.New(db), t.TempDir())
			t.Cleanup(func() { _ = svc.Close() })
			config, _ := json.Marshal(map[string]any{"imageModel": "fixture::image", "channels": []any{map[string]any{"id": "fixture", "enabled": true, "baseUrl": upstream.URL + "/v1", "apiKey": "fixture", "models": []string{"image"}, "modelProfiles": []any{map[string]any{"model": "image", "capability": "image", "protocol": "openai-image"}}}}})
			if err := svc.SaveLocalModelConfig(config); err != nil {
				t.Fatal(err)
			}
			workspace := NewCanvasWorkspace(db, svc.CanvasService(), svc.ResourceService(), svc)
			nodes := []any{map[string]any{"id": "target", "type": "image", "metadata": map[string]any{"model": "fixture::image", "prompt": "fixture scene", "size": "1024x1024", "quality": "standard", "count": "1"}}}
			connections := []any{}
			if edit {
				picture, err := base64.StdEncoding.DecodeString("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/a90AAAAASUVORK5CYII=")
				if err != nil {
					t.Fatal(err)
				}
				resource, err := svc.ResourceService().UploadLocalFile(group.ID, "source.png", int64(len(picture)), "image", 1, 1, 0, bytes.NewReader(picture))
				if err != nil {
					t.Fatal(err)
				}
				asset, _ := json.Marshal(map[string]any{"id": "source-asset", "kind": "image", "title": "source", "coverUrl": "", "tags": []string{}, "data": map[string]any{"storageKey": "resource:" + resource.ID, "width": 1, "height": 1, "bytes": len(picture), "mimeType": resource.MimeType}})
				if _, err := workspace.CreateAsset(token, asset); err != nil {
					t.Fatal(err)
				}
				nodes = append(nodes, map[string]any{"id": "source", "type": "image", "metadata": map[string]any{"status": "success", "assetId": "source-asset", "storageKey": "resource:" + resource.ID}})
				connections = append(connections, map[string]any{"id": "edge", "fromNodeId": "source", "toNodeId": "target"})
			}
			canvas, _ := json.Marshal(map[string]any{"id": "canvas", "revision": 0, "title": "fixture", "nodes": nodes, "connections": connections})
			if _, err := workspace.CreateCanvas(token, canvas); err != nil {
				t.Fatal(err)
			}
			rate := points.ImageRate{ModelKey: "fixture::image", Size: "1024x1024", Quality: "standard", PointsPerImage: 8, APICostMicros: 400000, AllowReferenceImage: edit}
			if _, err := points.New(db).SaveImageRates(0, []points.ImageRate{rate}, "owner"); err != nil {
				t.Fatal(err)
			}
			if _, _, err := teams.GrantPoints(group.ID, owner, "fund", 20, ""); err != nil {
				t.Fatal(err)
			}
			generation := NewGeneration(db, svc, svc.TaskService())
			quote, err := generation.Quote(token, "canvas", "target")
			if err != nil {
				t.Fatal(err)
			}
			charge, _, err := generation.Submit(token, GenerationRequest{OperationID: "submit", CanvasID: quote.CanvasID, NodeID: quote.NodeID, CanvasRevision: quote.CanvasRevision, ConfigRevision: quote.ConfigRevision, RateRevision: quote.Pricing.RateRevision})
			if err != nil {
				t.Fatal(err)
			}
			svc.StartWorker()
			t.Cleanup(func() {
				ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
				defer cancel()
				_ = svc.StopWorker(ctx)
			})
			select {
			case <-entered:
			case <-time.After(12 * time.Second):
				var task model.Task
				_ = db.First(&task, "id = ?", charge.TaskID).Error
				t.Fatalf("fake upstream did not receive %s: status=%s stage=%s error=%s", name, task.Status, task.Stage, task.Error)
			}
			if _, err := generation.Cancel(context.Background(), token, charge.TaskID); err != nil {
				t.Fatalf("team cancellation failed: %v", err)
			}
			_, refundErr := teams.ResolveGeneration(group.ID, charge.ID, owner, "refunded", "fixture review")
			var current model.TeamGenerationCharge
			if err := db.First(&current, "id = ?", charge.ID).Error; err != nil {
				t.Fatal(err)
			}
			if !errors.Is(refundErr, ErrGenerationReview) || current.Status != "reserved" || posts.Load() != 1 {
				t.Fatalf("refund crossed unconfirmed %s POST: refund=%v status=%s posts=%d", name, refundErr, current.Status, posts.Load())
			}
		})
	}
}
