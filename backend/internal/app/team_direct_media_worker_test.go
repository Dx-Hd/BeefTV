package app

import (
	"context"
	"encoding/json"
	"net"
	"path/filepath"
	"testing"
	"time"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/team"
)

func TestTeamDirectAudioVideoNoConnectionWorkerRefunds(t *testing.T) {
	pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	for _, kind := range []string{"audio", "video"} {
		t.Run(kind, func(t *testing.T) {
			listener, err := net.Listen("tcp", "127.0.0.1:0")
			if err != nil {
				t.Fatal(err)
			}
			address := listener.Addr().String()
			if err := listener.Close(); err != nil {
				t.Fatal(err)
			}
			dir := t.TempDir()
			svc, db := newManagedImageDirectService(t, filepath.Join(dir, "fixture.db"), dir)
			t.Cleanup(func() { closeDB(t, db) })
			t.Cleanup(func() { _ = svc.Close() })
			if err := db.Create(&model.Workspace{ID: "owner", Name: "fixture"}).Error; err != nil {
				t.Fatal(err)
			}
			teams := team.New(db)
			group, err := teams.Create("owner", "fixture")
			if err != nil {
				t.Fatal(err)
			}
			owner := team.Principal{WorkspaceID: "owner"}
			_, invitation, err := teams.Invite(group.ID, owner, team.RoleEditor, time.Now().Add(time.Hour))
			if err != nil {
				t.Fatal(err)
			}
			_, token, err := teams.Join(invitation, "fixture", "fixture", "fixture-password")
			if err != nil {
				t.Fatal(err)
			}
			protocol := "openai-audio"
			if kind == "video" {
				protocol = "newapi-channel-2"
			}
			config, _ := json.Marshal(map[string]any{kind + "Model": "fixture::model", "channels": []any{map[string]any{"id": "fixture", "enabled": true, "baseUrl": "http://" + address + "/v1", "apiKey": "fixture", "models": []string{"model"}, "modelProfiles": []any{map[string]any{"model": "model", "capability": kind, "protocol": protocol}}}}})
			if err := svc.SaveLocalModelConfig(config); err != nil {
				t.Fatal(err)
			}
			meta := map[string]any{"model": "fixture::model", "prompt": "fixture"}
			pricing := points.New(db)
			if kind == "audio" {
				meta["audioVoice"], meta["audioFormat"] = "alloy", "wav"
				if _, err := pricing.SaveAudioRates(0, []points.AudioRate{{ModelKey: "fixture::model", Voice: "alloy", Format: "wav", PointsPerThousand: 1000, APICostMicrosPerThousand: 200000}}, "owner"); err != nil {
					t.Fatal(err)
				}
			} else {
				meta["size"], meta["seconds"], meta["vquality"], meta["generateAudio"] = "16:9", "15", "720p", false
				if _, err := pricing.Save(0, []points.Rate{{ModelKey: "fixture::model", Resolution: "720p", PointsPerSecond: 2, APICostMicros: 550000}}, "owner"); err != nil {
					t.Fatal(err)
				}
			}
			if _, _, err := teams.GrantPoints(group.ID, owner, "fixture-fund", 500, ""); err != nil {
				t.Fatal(err)
			}
			workspace := team.NewCanvasWorkspace(db, svc.CanvasService(), svc.ResourceService(), svc)
			document, _ := json.Marshal(map[string]any{"id": "canvas", "revision": 0, "title": "fixture", "nodes": []any{map[string]any{"id": "node", "type": kind, "metadata": meta}}, "connections": []any{}})
			if _, err := workspace.CreateCanvas(token, document); err != nil {
				t.Fatal(err)
			}
			generation := team.NewGeneration(db, svc, svc.TaskService())
			quote, err := generation.Quote(token, "canvas", "node")
			if err != nil {
				t.Fatal(err)
			}
			charge, _, err := generation.Submit(token, team.GenerationRequest{OperationID: "fixture-operation", CanvasID: quote.CanvasID, NodeID: quote.NodeID, CanvasRevision: quote.CanvasRevision, ConfigRevision: quote.ConfigRevision, RateRevision: quote.Pricing.RateRevision})
			if err != nil {
				t.Fatal(err)
			}
			svc.StartWorker()
			t.Cleanup(func() {
				ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
				defer cancel()
				if err := svc.StopWorker(ctx); err != nil {
					t.Errorf("stop isolated worker: %v", err)
				}
			})
			var task model.Task
			deadline := time.Now().Add(15 * time.Second)
			for {
				if err := db.First(&task, "id = ?", charge.TaskID).Error; err != nil {
					t.Fatal(err)
				}
				if task.Status == model.TaskStatusFailed || time.Now().After(deadline) {
					break
				}
				time.Sleep(25 * time.Millisecond)
			}
			if task.Status != model.TaskStatusFailed {
				t.Fatalf("worker did not finish: status=%s stage=%s", task.Status, task.Stage)
			}
			var send model.ImageSubmission
			if err := db.Where("task_id = ?", task.ID).First(&send).Error; err != nil {
				t.Fatal(err)
			}
			if send.SendCount != 1 || send.TeamSendState != model.TeamSendNotSent {
				t.Fatalf("no-connection evidence: count=%d state=%s stage=%s", send.SendCount, send.TeamSendState, task.Stage)
			}
			if _, err := teams.ReconcileBatch(context.Background(), ""); err != nil {
				t.Fatal(err)
			}
			var stored model.TeamGenerationCharge
			var account model.TeamPointAccount
			if err := db.First(&stored, "id = ?", charge.ID).Error; err != nil {
				t.Fatal(err)
			}
			if err := db.First(&account, "team_id = ?", group.ID).Error; err != nil {
				t.Fatal(err)
			}
			if stored.Status != "refunded" || account.Balance != 500 {
				t.Fatalf("automatic reconciliation: charge=%s balance=%d stage=%s", stored.Status, account.Balance, task.Stage)
			}
		})
	}
}
