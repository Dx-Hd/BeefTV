package team

import (
	"bytes"
	"context"
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"image"
	"image/png"
	"io"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"sync"
	"testing"
	"time"

	cw "infinite-canvas/backend/internal/canvasworkflow"
	"infinite-canvas/backend/internal/model"
)

func newWorkflowGraphFixture(t *testing.T) workflowRunFixture {
	t.Helper()
	f := newWorkflowChainFixture(t)
	definition := f.template.Definition
	third := definition.Nodes[1]
	third.ID, third.Title = "third", "分支图片"
	third.Config = map[string]any{"modelOption": "fixture::image", "prompt": "引用第一张生成分支", "size": "1024x1024", "quality": "standard"}
	independent := definition.Nodes[0]
	independent.ID, independent.Title = "independent", "独立图片"
	independent.Config = map[string]any{"modelOption": "fixture::image", "prompt": "独立生成", "size": "1024x1024", "quality": "standard"}
	definition.Nodes = append(definition.Nodes, third, independent)
	definition.Edges = append(definition.Edges, cw.Edge{From: "first", To: "third", FromPort: "output", ToPort: "referenceImages"})
	definition.OutputNodeIDs = []string{"third", "first", "independent"}
	template, err := f.workspace.CreateWorkflow(f.token, cw.CreateRequest{Name: "合成分支", Definition: definition}, workflowRunCatalog{})
	if err != nil {
		t.Fatal(err)
	}
	nodes := []any{
		map[string]any{"id": "frame", "type": "reusable-workflow"},
		map[string]any{"id": "instance", "type": "workflow-control", "parentId": "frame", "metadata": map[string]any{"reusableWorkflow": map[string]any{"templateId": template.ID, "templateRevision": template.Revision, "definition": template.Definition}}},
	}
	for _, id := range []string{"first", "second", "third", "independent"} {
		nodes = append(nodes, map[string]any{"id": "slot-" + id, "type": "image", "parentId": "frame", "metadata": map[string]any{"workflowSlot": map[string]any{"instanceId": "instance", "nodeId": id, "role": "operation", "mediaType": "image"}}})
	}
	doc, _ := json.Marshal(map[string]any{"id": "graph-canvas", "revision": 0, "title": "分支画布", "nodes": nodes, "connections": []any{
		map[string]any{"id": "edge-first-second", "fromNodeId": "slot-first", "toNodeId": "slot-second"},
		map[string]any{"id": "edge-first-third", "fromNodeId": "slot-first", "toNodeId": "slot-third"},
	}})
	canvas, err := f.workspace.CreateCanvas(f.token, doc)
	if err != nil {
		t.Fatal(err)
	}
	f.template = template
	f.request = TeamWorkflowStart{CanvasID: canvas.ID, InstanceID: "instance", CanvasRevision: canvas.Revision, TemplateRevision: template.Revision, ClientOperationID: "graph-intent"}
	return f
}

func TestTeamWorkflowGraphBranchesOutputsAndOriginalRecovery(t *testing.T) {
	f := newWorkflowGraphFixture(t)
	run := f.start(t)
	if replay := f.start(t); replay.ID != run.ID || f.count(t, &model.Task{}) != 0 {
		t.Fatal("replaying the run intent created another operation")
	}
	otherTeam, err := f.service.Create("owner", "其他团队")
	if err != nil {
		t.Fatal(err)
	}
	_, outsider := workflowRunMember(t, f.service, otherTeam.ID, f.owner, "graph-outsider", RoleEditor)
	if found, err := f.workspace.FindTeamWorkflowRun(outsider, run.CanvasID, run.InstanceID, f.generation); err != nil || found != nil {
		t.Fatalf("other team found a run: %+v %v", found, err)
	}
	// A running instance keeps its own graph even if its template is removed.
	if err := f.workspace.DeleteWorkflow(f.token, f.template.ID); err != nil {
		t.Fatal(err)
	}
	var firstResource string
	resources := map[string]string{}
	operations := map[string]bool{}
	for i, expected := range []struct{ node, reference string }{{"first", ""}, {"independent", ""}, {"second", "slot-first"}, {"third", "slot-first"}} {
		if run.StepIndex != i || run.Steps[i].NodeID != expected.node || run.ReferenceNodeID != expected.reference || operations[run.StepOperationID] {
			t.Fatalf("incorrect branch step: %+v", run)
		}
		operations[run.StepOperationID] = true
		confirmation := workflowChainConfirmation(t, f, run, expected.reference)
		if _, err := f.workspace.ConfirmTeamWorkflowRun(f.viewer, run.ID, confirmation, f.generation); !errors.Is(err, ErrForbidden) {
			t.Fatalf("viewer confirmed a branch: %v", err)
		}
		if _, err := f.workspace.ConfirmTeamWorkflowRun(f.other, run.ID, confirmation, f.generation); !errors.Is(err, ErrForbidden) {
			t.Fatalf("another member confirmed a branch: %v", err)
		}
		if i == 3 {
			var wg sync.WaitGroup
			for j := 0; j < 2; j++ {
				wg.Add(1)
				go func() {
					defer wg.Done()
					_, _ = f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, confirmation, f.generation)
				}()
			}
			wg.Wait()
			run, err = f.workspace.GetTeamWorkflowRun(f.token, run.ID, f.generation)
		} else {
			run, err = f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, confirmation, f.generation)
		}
		if err != nil || run.Status != "running" || run.TaskID == "" || f.count(t, &model.Task{}) != int64(i+1) || f.count(t, &model.TeamGenerationCharge{}) != int64(i+1) {
			t.Fatalf("step %d admission: %+v %v", i, run, err)
		}
		originalTask := run.TaskID
		if replay, err := f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, confirmation, f.generation); err != nil || replay.TaskID != originalTask || f.count(t, &model.Task{}) != int64(i+1) {
			t.Fatalf("confirmation replay: %+v %v", replay, err)
		}
		if expected.reference != "" {
			var task model.Task
			if err := f.db.Where("id = ? AND user_id = ?", originalTask, f.team.ID).First(&task).Error; err != nil {
				t.Fatal(err)
			}
			var input struct{ model.TeamMediaReferences }
			if err := json.Unmarshal([]byte(task.InputJSON), &input); err != nil || len(input.Images) != 1 || input.Images[0].StorageKey != "resource:"+firstResource {
				t.Fatalf("branch used a different reference: %+v %v", input, err)
			}
		}
		var resource string
		run, resource = deliverWorkflowChainStep(t, f, run)
		resources[expected.node] = resource
		if i == 0 {
			firstResource = resource
		}
		if i < 3 {
			if run.Status != "waiting_next" {
				t.Fatalf("step %d did not wait: %+v", i, run)
			}
			// Recreate only the service objects against the same temporary database.
			f.workspace = NewCanvasWorkspace(f.db, f.app.CanvasService(), f.app.ResourceService(), f.app)
			f.generation = NewGeneration(f.db, f.app, f.tasks)
			run, err = f.workspace.PrepareNextTeamWorkflowStep(f.token, run.ID, confirmation.StepOperationID)
			if err != nil {
				t.Fatal(err)
			}
		} else if run.Status != "succeeded" {
			t.Fatalf("graph did not complete: %+v", run)
		}
	}
	if len(run.Outputs) != 3 {
		t.Fatalf("missing outputs: %+v", run.Outputs)
	}
	for i, node := range []string{"third", "first", "independent"} {
		if run.Outputs[i].NodeID != node || run.Outputs[i].ResourceID != resources[node] {
			t.Fatalf("output %d was not the original result: %+v", i, run.Outputs)
		}
	}
	account, err := f.service.PointAccount(f.team.ID, f.owner)
	if err != nil || account.Account.Balance != 8 {
		t.Fatalf("incorrect graph balance: %+v %v", account.Account, err)
	}
}

func TestTeamWorkflowGraphEarlierReferenceChangeBlocksNext(t *testing.T) {
	f := newWorkflowGraphFixture(t)
	run := f.start(t)
	var firstResource string
	for i, reference := range []string{"", "", "slot-first"} {
		confirmation := workflowChainConfirmation(t, f, run, reference)
		var err error
		run, err = f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, confirmation, f.generation)
		if err != nil {
			t.Fatal(err)
		}
		var resource string
		run, resource = deliverWorkflowChainStep(t, f, run)
		if i == 0 {
			firstResource = resource
		}
		if i == 2 {
			if err := f.db.Model(&model.Resource{}).Where("id = ?", firstResource).Update("e_tag", "changed").Error; err != nil {
				t.Fatal(err)
			}
			if _, err := f.workspace.PrepareNextTeamWorkflowStep(f.token, run.ID, confirmation.StepOperationID); !errors.Is(err, ErrGenerationChanged) {
				t.Fatalf("changed earlier branch reference was accepted: %v", err)
			}
			break
		}
		run, err = f.workspace.PrepareNextTeamWorkflowStep(f.token, run.ID, confirmation.StepOperationID)
		if err != nil {
			t.Fatal(err)
		}
	}
	if f.count(t, &model.Task{}) != 3 || f.count(t, &model.TeamGenerationCharge{}) != 3 {
		t.Fatal("changed earlier reference created another task or charge")
	}
}

func TestTeamWorkflowGraphDeclinedAndUnknownStepsDoNotPurchase(t *testing.T) {
	for _, state := range []string{"cancel", "unknown"} {
		t.Run(state, func(t *testing.T) {
			f := newWorkflowGraphFixture(t)
			run := f.start(t)
			first := workflowChainConfirmation(t, f, run, "")
			var err error
			run, err = f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, first, f.generation)
			if err != nil {
				t.Fatal(err)
			}
			run, _ = deliverWorkflowChainStep(t, f, run)
			run, err = f.workspace.PrepareNextTeamWorkflowStep(f.token, run.ID, first.StepOperationID)
			if err != nil {
				t.Fatal(err)
			}
			confirmation := workflowChainConfirmation(t, f, run, "")
			if state == "cancel" {
				run, err = f.workspace.CancelTeamWorkflowRun(context.Background(), f.token, run.ID, f.generation)
				if err != nil || run.Status != "cancelled" {
					t.Fatalf("cancelled quote: %+v %v", run, err)
				}
				if _, err := f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, confirmation, f.generation); err == nil {
					t.Fatal("cancelled confirmation was accepted")
				}
			} else {
				updates := map[string]any{"status": "submitting", "confirmed_points": confirmation.Points, "config_revision": confirmation.ConfigRevision, "rate_revision": confirmation.RateRevision}
				if err := f.db.Model(&model.TeamCanvasWorkflowRun{}).Where("id = ?", run.ID).Updates(updates).Error; err != nil {
					t.Fatal(err)
				}
				if err := f.db.Model(&model.TeamCanvasWorkflowRunStep{}).Where("run_id = ? AND sequence = ?", run.ID, run.StepIndex).Updates(updates).Error; err != nil {
					t.Fatal(err)
				}
				for _, action := range []func() (TeamWorkflowRun, error){
					func() (TeamWorkflowRun, error) { return f.workspace.GetTeamWorkflowRun(f.token, run.ID, f.generation) },
					func() (TeamWorkflowRun, error) {
						return f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, confirmation, f.generation)
					},
					func() (TeamWorkflowRun, error) {
						return f.workspace.RecoverTeamWorkflowDelivery(context.Background(), f.token, run.ID, f.generation)
					},
				} {
					view, err := action()
					if err != nil || view.Status != "checking" {
						t.Fatalf("unknown step was not retained: %+v %v", view, err)
					}
				}
			}
			if f.count(t, &model.Task{}) != 1 || f.count(t, &model.TeamGenerationCharge{}) != 1 {
				t.Fatal(fmt.Sprintf("%s state created another purchase", state))
			}
		})
	}
}

func TestTeamWorkflowGraphFrozenCanvasAndLegacyLinearRun(t *testing.T) {
	t.Run("changed output or connections", func(t *testing.T) {
		for _, change := range []string{"output", "connection"} {
			t.Run(change, func(t *testing.T) {
				f := newWorkflowGraphFixture(t)
				raw, err := f.workspace.Canvas(f.token, f.request.CanvasID)
				if err != nil {
					t.Fatal(err)
				}
				var doc struct {
					Revision    int64            `json:"revision"`
					Nodes       []map[string]any `json:"nodes"`
					Connections []map[string]any `json:"connections"`
				}
				if err := json.Unmarshal(raw, &doc); err != nil {
					t.Fatal(err)
				}
				if change == "output" {
					for _, node := range doc.Nodes {
						if node["id"] == "instance" {
							metadata := node["metadata"].(map[string]any)
							control := metadata["reusableWorkflow"].(map[string]any)
							definition := control["definition"].(map[string]any)
							definition["outputNodeIds"] = []string{"second"}
						}
					}
				} else {
					doc.Connections[1]["fromNodeId"] = "slot-independent"
				}
				patch, _ := json.Marshal(map[string]any{"nodes": doc.Nodes, "connections": doc.Connections})
				summary, _, err := f.workspace.CommitCanvas(f.token, f.request.CanvasID, doc.Revision, patch)
				if err != nil {
					t.Fatal(err)
				}
				f.request.CanvasRevision = summary.Revision
				if _, err := f.workspace.StartTeamWorkflowRun(f.token, f.template.ID, f.request); err == nil || f.count(t, &model.Task{}) != 0 || f.count(t, &model.TeamGenerationCharge{}) != 0 {
					t.Fatalf("changed %s was accepted: %v", change, err)
				}
			})
		}
	})
	t.Run("legacy linear snapshot", func(t *testing.T) {
		f := newWorkflowChainFixture(t)
		run := f.start(t)
		var steps []model.TeamCanvasWorkflowRunStep
		if err := f.db.Where("run_id = ?", run.ID).Order("sequence").Find(&steps).Error; err != nil {
			t.Fatal(err)
		}
		for _, step := range steps {
			var frozen frozenWorkflowImageNode
			if err := json.Unmarshal([]byte(step.NodeJSON), &frozen); err != nil {
				t.Fatal(err)
			}
			old, _ := json.Marshal(frozen.Node)
			if err := f.db.Model(&model.TeamCanvasWorkflowRunStep{}).Where("id = ?", step.ID).Update("node_json", string(old)).Error; err != nil {
				t.Fatal(err)
			}
		}
		for i, ref := range []string{"", "slot-first"} {
			confirmation := workflowChainConfirmation(t, f, run, ref)
			var err error
			run, err = f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, confirmation, f.generation)
			if err != nil {
				t.Fatal(err)
			}
			run, _ = deliverWorkflowChainStep(t, f, run)
			if i == 0 {
				run, err = f.workspace.PrepareNextTeamWorkflowStep(f.token, run.ID, confirmation.StepOperationID)
				if err != nil {
					t.Fatal(err)
				}
			}
		}
		if run.Status != "succeeded" || len(run.Outputs) != 1 || run.Outputs[0].NodeID != "second" || f.count(t, &model.Task{}) != 2 {
			t.Fatalf("legacy run was not recovered: %+v", run)
		}
	})
}

func TestTeamWorkflowGraphOrdersAndValidatesMultipleReferences(t *testing.T) {
	f := newWorkflowGraphFixture(t)
	definition := f.template.Definition
	definition.Edges = append(definition.Edges, cw.Edge{From: "independent", To: "third", FromPort: "output", ToPort: "referenceImages", Order: 1})
	graph, err := teamWorkflowImageGraph(definition)
	if err != nil || len(graph.Inputs["third"]) != 2 || graph.Inputs["third"][0] != "first" || graph.Inputs["third"][1] != "independent" {
		t.Fatalf("ordered references: %+v %v", graph.Inputs["third"], err)
	}
	definition.Edges = append(definition.Edges, cw.Edge{From: "first", To: "third", FromPort: "output", ToPort: "referenceImages", Order: 2})
	if _, err := teamWorkflowImageGraph(definition); err == nil {
		t.Fatal("duplicate predecessor was accepted")
	}
}

func TestTeamWorkflowGraphFakeUpstream(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
	var encodedPicture bytes.Buffer
	if err := png.Encode(&encodedPicture, image.NewRGBA(image.Rect(0, 0, 2, 2))); err != nil {
		t.Fatal(err)
	}
	picture := encodedPicture.Bytes()
	type observed struct {
		path, prompt string
		err          error
	}
	requests := make(chan observed, 4)
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		entry := observed{path: r.URL.Path}
		switch r.URL.Path {
		case "/v1/images/generations":
			var body map[string]any
			entry.err = json.NewDecoder(r.Body).Decode(&body)
			entry.prompt, _ = body["prompt"].(string)
		case "/v1/images/edits":
			entry.err = r.ParseMultipartForm(1 << 20)
			if entry.err == nil {
				entry.prompt = r.FormValue("prompt")
				files := r.MultipartForm.File["image"]
				if len(files) != 1 {
					entry.err = errors.New("missing branch reference")
				} else if file, openErr := files[0].Open(); openErr != nil {
					entry.err = openErr
				} else {
					data, readErr := io.ReadAll(file)
					_ = file.Close()
					if readErr != nil || !bytes.Equal(data, picture) {
						entry.err = errors.New("branch reference bytes changed")
					}
				}
			}
		default:
			entry.err = errors.New("unexpected fake upstream path")
		}
		requests <- entry
		if entry.err != nil {
			w.WriteHeader(http.StatusBadRequest)
			return
		}
		w.Header().Set("Content-Type", "application/json")
		_ = json.NewEncoder(w).Encode(map[string]any{"data": []map[string]string{{"b64_json": base64.StdEncoding.EncodeToString(picture)}}})
	}))
	t.Cleanup(upstream.Close)
	f := newWorkflowGraphFixture(t)
	config, _ := json.Marshal(map[string]any{"imageModel": "fixture::image", "channels": []any{map[string]any{"id": "fixture", "enabled": true, "baseUrl": upstream.URL + "/v1", "apiKey": "fixture", "models": []string{"image"}, "modelProfiles": []any{map[string]any{"model": "image", "capability": "image", "protocol": "openai-image"}}}}})
	if err := f.app.SaveLocalModelConfig(config); err != nil {
		t.Fatal(err)
	}
	f.generation = NewGeneration(f.db, f.app, f.app.TaskService())
	run := f.start(t)
	f.app.StartWorker()
	t.Cleanup(func() {
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		_ = f.app.StopWorker(ctx)
	})
	for i, expected := range []struct{ ref, path, prompt string }{
		{"", "/v1/images/generations", "第一张合成图"},
		{"", "/v1/images/generations", "独立生成"},
		{"slot-first", "/v1/images/edits", "参考第一张继续生成"},
		{"slot-first", "/v1/images/edits", "引用第一张生成分支"},
	} {
		confirmation := workflowChainConfirmation(t, f, run, expected.ref)
		run, err = f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, confirmation, f.generation)
		if err != nil {
			t.Fatal(err)
		}
		deadline := time.After(20 * time.Second)
		for {
			run, err = f.workspace.GetTeamWorkflowRun(f.token, run.ID, f.generation)
			if err != nil || run.Status == "failed" || run.Status == "cancelled" {
				t.Fatalf("branch step %d: %+v %v", i, run, err)
			}
			if run.Status == "waiting_next" || run.Status == "succeeded" {
				break
			}
			select {
			case <-time.After(100 * time.Millisecond):
			case <-deadline:
				var task model.Task
				taskErr := f.db.Select("id", "status", "stage", "error", "error_code", "attempts", "lease_owner").Where("id = ?", run.TaskID).First(&task).Error
				t.Fatalf("branch step %d timed out: %+v; task status=%s stage=%s error=%s code=%s attempts=%d leased=%t read=%v pendingRequests=%d", i, run, task.Status, task.Stage, task.Error, task.ErrorCode, task.Attempts, task.LeaseOwner != "", taskErr, len(requests))
			}
		}
		select {
		case observed := <-requests:
			if observed.err != nil || observed.path != expected.path || observed.prompt != expected.prompt {
				t.Fatalf("fake upstream step %d: %+v", i, observed)
			}
		default:
			t.Fatal("missing fake upstream request")
		}
		if i < 3 {
			run, err = f.workspace.PrepareNextTeamWorkflowStep(f.token, run.ID, confirmation.StepOperationID)
			if err != nil {
				t.Fatal(err)
			}
		}
	}
	if run.Status != "succeeded" || len(run.Outputs) != 3 || f.count(t, &model.Task{}) != 4 || f.count(t, &model.TeamGenerationCharge{}) != 4 {
		t.Fatalf("fake branch outputs: %+v", run)
	}
	select {
	case extra := <-requests:
		t.Fatalf("unexpected additional request: %+v", extra)
	default:
	}
}
