package taskbinding_test

import (
	"encoding/json"
	"path/filepath"
	"reflect"
	"testing"
	"time"

	"gorm.io/driver/sqlite"
	"gorm.io/gorm"
	"gorm.io/gorm/logger"

	"infinite-canvas/backend/internal/assistantturns"
	"infinite-canvas/backend/internal/canvas"
	"infinite-canvas/backend/internal/database"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/operations"
	"infinite-canvas/backend/internal/repository"
	localtask "infinite-canvas/backend/internal/task"
)

// Only the composition-root ports are substituted. Registry idempotency,
// taskbinding, canvas saves/CAS and task recovery all use production code.
// Unused Domain methods deliberately panic rather than reaching external services.
type projectionReproDomain struct {
	operations.Domain
	canvas *canvas.Service
	db     *gorm.DB
}

func (d *projectionReproDomain) BindDomain(tx *gorm.DB) operations.Domain {
	return &projectionReproDomain{canvas: canvas.New(repository.New(tx), nil), db: tx}
}

func (d *projectionReproDomain) UserCanvasProject(userID, id string) (json.RawMessage, error) {
	return d.canvas.UserCanvasProject(userID, id)
}

func (d *projectionReproDomain) WorkspaceTask(userID, id string) (*model.Task, error) {
	var task model.Task
	err := d.db.First(&task, "user_id = ? AND id = ?", userID, id).Error
	return &task, err
}

func (d *projectionReproDomain) GenerationOutputs(taskID string) ([]localtask.CanonicalOutput, error) {
	var results []model.Result
	if err := d.db.Where("task_id = ? AND kind = ?", taskID, "generation_output").Find(&results).Error; err != nil {
		return nil, err
	}
	return localtask.DecodeOutputResults(results)
}

func (d *projectionReproDomain) OwnedReadyResource(userID, id string) (*model.Resource, error) {
	var resource model.Resource
	err := d.db.First(&resource, "user_id = ? AND id = ? AND status = ?", userID, id, model.ResourceStatusReady).Error
	return &resource, err
}

func (d *projectionReproDomain) OwnedAsset(userID, id string) (*model.Asset, error) {
	var asset model.Asset
	err := d.db.First(&asset, "user_id = ? AND id = ?", userID, id).Error
	return &asset, err
}

func (d *projectionReproDomain) BindExistingCanvasNode(userID string, patch canvas.TaskOutputBind) (canvas.TaskOutputBindResult, error) {
	return d.canvas.BindTaskOutputToExistingNode(userID, patch)
}

func newProjectionReproDomain(t *testing.T) *projectionReproDomain {
	t.Helper()
	db, err := gorm.Open(sqlite.Open(filepath.Join(t.TempDir(), "projection.db")), &gorm.Config{Logger: logger.Default.LogMode(logger.Silent)})
	if err != nil {
		t.Fatal(err)
	}
	conn, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	conn.SetMaxOpenConns(1)
	t.Cleanup(func() { _ = conn.Close() })
	if err := database.MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&model.Workspace{ID: "local", Name: "Synthetic workspace"}).Error; err != nil {
		t.Fatal(err)
	}
	return &projectionReproDomain{canvas: canvas.New(repository.New(db), nil), db: db}
}

func canvasBindTestDocument(t *testing.T, svc *projectionReproDomain, canvasID string) map[string]any {
	t.Helper()
	raw, err := svc.UserCanvasProject("local", canvasID)
	if err != nil {
		t.Fatal(err)
	}
	var doc map[string]any
	if err := json.Unmarshal(raw, &doc); err != nil {
		t.Fatal(err)
	}
	return doc
}

func saveCanvasBindTestDocument(t *testing.T, svc *projectionReproDomain, doc map[string]any) {
	t.Helper()
	raw, err := json.Marshal(doc)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := svc.canvas.UpsertUserCanvasProject("local", raw); err != nil {
		t.Fatal(err)
	}
}

func canvasBindTestNodeMetadata(t *testing.T, svc *projectionReproDomain, canvasID, nodeID string) map[string]any {
	t.Helper()
	for _, raw := range canvasBindTestDocument(t, svc, canvasID)["nodes"].([]any) {
		node := raw.(map[string]any)
		if node["id"] == nodeID {
			return node["metadata"].(map[string]any)
		}
	}
	t.Fatal("synthetic node missing")
	return nil
}

func canvasBindTestRevision(t *testing.T, svc *projectionReproDomain, canvasID string) int64 {
	return int64(canvasBindTestDocument(t, svc, canvasID)["revision"].(float64))
}

// Cleared media replays as cleared, not bound. Manual edits, task replacement
// and deletion keep their distinct semantics; nothing restores cleared media.
func TestTaskBindingProjectionAfterCanvasSaveRepro(t *testing.T) {
	for _, kind := range []string{"image", "video", "audio"} {
		for _, edit := range []string{"unchanged", "manual_content", "clear_empty", "clear_omitted", "replace_task", "delete_node"} {
			t.Run(kind+"/"+edit, func(t *testing.T) {
				svc := newProjectionReproDomain(t)
				canvasID, revision := "projection-canvas", int64(0)
				now := time.Now()
				task := model.Task{
					ID: "projection-task", UserID: "local", ProjectID: canvasID,
					Type: "canvas_" + kind, Status: model.TaskStatusSucceeded,
					InputJSON: `{"metadata":{"source":"canvas","nodeId":"projection-node"}}`,
					CreatedAt: now, UpdatedAt: now, CompletedAt: &now,
				}
				mime := map[string]string{"image": "image/png", "video": "video/mp4", "audio": "audio/wav"}[kind]
				resource := model.Resource{ID: "projection-resource", UserID: "local", Kind: kind, Status: model.ResourceStatusReady, MimeType: mime, Size: 128}
				asset := model.Asset{ID: "projection-asset", UserID: "local", Kind: kind, PayloadJSON: `{"data":{"storageKey":"resource:projection-resource"}}`}
				binding := localtask.OutputBinding(task, 0)
				output := localtask.CanonicalOutput{OutputIndex: 0, MediaType: kind, ResourceID: resource.ID, MaterializedAssetID: asset.ID, TargetBinding: &binding}
				payload, err := localtask.EncodeOutputPayload(output)
				if err != nil {
					t.Fatal(err)
				}
				result := model.Result{ID: "projection-result", UserID: "local", TaskID: task.ID, Kind: "generation_output", Payload: payload, CreatedAt: now}
				for _, row := range []any{&resource, &asset, &task, &result} {
					if err := svc.db.Create(row).Error; err != nil {
						t.Fatal(err)
					}
				}
				saveCanvasBindTestDocument(t, svc, map[string]any{
					"id": canvasID, "title": "Projection repro", "revision": revision,
					"nodes":       []any{map[string]any{"id": "projection-node", "type": kind, "title": "Keep title", "metadata": map[string]any{"taskId": task.ID}}},
					"connections": []any{},
				})
				assertReady := func() {
					t.Helper()
					projection, _, _, err := assistantturns.ProjectTaskInTx(svc.db, "local", task)
					if err != nil || projection.Outcome.Phase != "ready" {
						t.Fatalf("task outcome = %s, err=%v", projection.Outcome.Phase, err)
					}
				}
				assertReady()
				if meta := canvasBindTestNodeMetadata(t, svc, canvasID, "projection-node"); meta["storageKey"] != nil {
					t.Fatal("ready task unexpectedly already bound")
				}
				registry := operations.NewRegistry(svc, operations.NewStore(svc.db))
				operations.RegisterDefaultOps(registry)
				params, err := json.Marshal(map[string]any{"canvasId": canvasID, "taskId": task.ID, "nodeId": "projection-node", "outputIndex": 0})
				if err != nil {
					t.Fatal(err)
				}
				opID := localtask.AttachNodeEffectKey(task.ID, "projection-node", 0)
				execute := func() operations.Result {
					t.Helper()
					result, err := registry.Execute(operations.Request{Op: "canvas.task.bind", OpID: opID, UserID: "local", Caller: operations.ManualCaller(false), Params: params})
					if err != nil {
						t.Fatal(err)
					}
					return result
				}
				first := execute()
				meta := canvasBindTestNodeMetadata(t, svc, canvasID, "projection-node")
				originalContent := "/api/resources/" + resource.ID + "/file"
				if first.Replayed || meta["taskId"] != task.ID || meta["storageKey"] != "resource:"+resource.ID || meta["content"] != originalContent || meta["assetId"] != asset.ID {
					t.Fatalf("first bind not persisted: replay=%v metadata=%#v", first.Replayed, meta)
				}
				readReceipt := func() model.AgentOpRecord {
					t.Helper()
					var record model.AgentOpRecord
					if err := svc.db.First(&record, "user_id = ? AND op_id = ?", "local", opID).Error; err != nil {
						t.Fatal(err)
					}
					return record
				}
				storedReceipt := readReceipt()
				doc := canvasBindTestDocument(t, svc, canvasID)
				node := doc["nodes"].([]any)[0].(map[string]any)
				meta = node["metadata"].(map[string]any)
				switch edit {
				case "manual_content":
					meta["content"] = "manual-content"
					node["title"] = "Manual title"
				case "clear_empty", "clear_omitted":
					for _, key := range []string{"content", "storageKey", "assetId", "resourceId", "url", "dataUrl", "previewContent", "videoPreview"} {
						if edit == "clear_empty" {
							meta[key] = ""
						} else {
							delete(meta, key)
						}
					}
				case "replace_task":
					meta["taskId"] = "newer-task"
				case "delete_node":
					doc["nodes"] = []any{}
				}
				saveCanvasBindTestDocument(t, svc, doc)
				saved := canvasBindTestDocument(t, svc, canvasID)
				if edit == "clear_empty" || edit == "clear_omitted" {
					savedNode := saved["nodes"].([]any)[0].(map[string]any)
					savedMeta := savedNode["metadata"].(map[string]any)
					if canvas.NodeHasMedia(savedNode) || savedMeta["taskId"] != task.ID || savedMeta["status"] != "success" {
						t.Fatalf("save did not retain task identity while clearing media: %#v", savedNode)
					}
				}
				savedRevision := canvasBindTestRevision(t, svc, canvasID)
				wantStatus := "bound"
				if edit == "replace_task" {
					wantStatus = "replaced"
				} else if edit == "delete_node" {
					wantStatus = "deleted"
				} else if edit == "clear_empty" || edit == "clear_omitted" {
					wantStatus = "cleared"
				}
				for pass := 0; pass < 2; pass++ {
					replay := execute()
					projected := replay.Result.(map[string]any)
					if !replay.Replayed || replay.Revision != savedRevision || projected["bindingStatus"] != wantStatus || projected["applied"] != true {
						t.Fatalf("unexpected replay: %#v", replay)
					}
					historical := projected["historical"].(map[string]any)
					if historical["content"] != originalContent {
						t.Fatalf("lost historical media: %#v", historical)
					}
					if edit == "clear_empty" || edit == "clear_omitted" {
						for _, key := range []string{"content", "storageKey", "assetId", "resourceId"} {
							if projected[key] != nil {
								t.Fatalf("cleared current field %s leaked from history: %#v", key, projected[key])
							}
						}
					}
					if edit == "manual_content" && projected["content"] != "manual-content" {
						t.Fatal("manual content overwritten")
					}
					// Match app.executeCanvasTaskBind's error-only adapter, while
					// running the real task recovery loop without unrelated app wiring.
					if err := localtask.RecoverCanvasTaskBindings(localtask.CanvasBindDeps{
						Repo: repository.New(svc.db), HasWorkspaceOps: true,
						Intents: func(model.Task) []localtask.CanvasBindingIntent {
							return localtask.CanvasBindingIntents(task.ID, []localtask.CanonicalOutput{output})
						},
						ExecuteCanvasBind: func(current model.Task, nodeID string, index int) error {
							if current.ID != task.ID || nodeID != "projection-node" || index != 0 {
								t.Fatal("unexpected recovery target")
							}
							_, err := registry.Execute(operations.Request{Op: "canvas.task.bind", OpID: opID, UserID: "local", Caller: operations.ManualCaller(false), Params: params})
							return err
						},
					}, task); err != nil {
						t.Fatal(err)
					}
					if after := canvasBindTestDocument(t, svc, canvasID); !reflect.DeepEqual(saved, after) {
						t.Fatalf("replay/recovery modified saved canvas: before=%#v after=%#v", saved, after)
					}
				}
				assertReady()
				if after := readReceipt(); !reflect.DeepEqual(storedReceipt, after) {
					t.Fatal("replay/recovery modified durable receipt")
				}
				var count int64
				if err := svc.db.Model(&model.AgentOpRecord{}).Where("user_id = ? AND op_id = ?", "local", opID).Count(&count).Error; err != nil || count != 1 {
					t.Fatalf("receipt count=%d err=%v", count, err)
				}
				t.Logf("task=ready replay=%s; canvas revision=%d unchanged; historical media retained; receipt count=1", wantStatus, savedRevision)
				if edit == "clear_empty" || edit == "clear_omitted" {
					t.Log("cleared media projects as cleared; recovery did not restore media")
				}
			})
		}
	}
}
