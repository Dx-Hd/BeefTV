package team

import (
	"bytes"
	"context"
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	cw "infinite-canvas/backend/internal/canvasworkflow"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	localtask "infinite-canvas/backend/internal/task"
)

func newWorkflowChainFixture(t *testing.T) workflowRunFixture {
	t.Helper()
	f := newWorkflowRunFixture(t)
	if err := f.db.AutoMigrate(&model.TeamCanvasWorkflowRunStep{}); err != nil {
		t.Fatal(err)
	}
	nodes := []cw.Node{
		{ID: "first", Title: "第一张", Role: "operation", MediaType: "image", OperationID: "generate.image", OperationVersion: 1, Config: map[string]any{"modelOption": "fixture::image", "prompt": "第一张合成图", "size": "1024x1024", "quality": "standard"}},
		{ID: "second", Title: "第二张", Role: "operation", MediaType: "image", OperationID: "generate.image", OperationVersion: 1, Config: map[string]any{"modelOption": "fixture::image", "prompt": "参考第一张继续生成", "size": "1024x1024", "quality": "standard"}},
	}
	definition := cw.Definition{Version: 1, Nodes: nodes, Edges: []cw.Edge{{From: "first", To: "second", FromPort: "output", ToPort: "referenceImages"}}, OutputNodeIDs: []string{"second"}}
	var err error
	f.template, err = f.workspace.CreateWorkflow(f.token, cw.CreateRequest{Name: "合成双图", Definition: definition}, workflowRunCatalog{})
	if err != nil {
		t.Fatal(err)
	}
	document, err := json.Marshal(map[string]any{"id": "chain-canvas", "revision": 0, "title": "合成画布", "nodes": []any{
		map[string]any{"id": "frame", "type": "reusable-workflow", "title": "工作流"},
		map[string]any{"id": "instance", "type": "workflow-control", "parentId": "frame", "metadata": map[string]any{"reusableWorkflow": map[string]any{"templateId": f.template.ID, "templateRevision": f.template.Revision, "definition": f.template.Definition}}},
		map[string]any{"id": "slot-first", "type": "image", "parentId": "frame", "metadata": map[string]any{"workflowSlot": map[string]any{"instanceId": "instance", "nodeId": "first", "role": "operation", "mediaType": "image"}}},
		map[string]any{"id": "slot-second", "type": "image", "parentId": "frame", "metadata": map[string]any{"workflowSlot": map[string]any{"instanceId": "instance", "nodeId": "second", "role": "operation", "mediaType": "image"}}},
	}, "connections": []any{map[string]any{"id": "edge", "fromNodeId": "slot-first", "toNodeId": "slot-second"}}})
	if err != nil {
		t.Fatal(err)
	}
	canvas, err := f.workspace.CreateCanvas(f.token, document)
	if err != nil {
		t.Fatal(err)
	}
	f.request = TeamWorkflowStart{CanvasID: canvas.ID, InstanceID: "instance", CanvasRevision: canvas.Revision, TemplateRevision: f.template.Revision, ClientOperationID: "chain-intent"}
	if _, err := points.New(f.db).SaveImageRates(1, []points.ImageRate{{ModelKey: "fixture::image", Size: "1024x1024", Quality: "standard", PointsPerImage: 8, APICostMicros: 987654, AllowReferenceImage: true}}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, _, err := f.service.GrantPoints(f.team.ID, f.owner, "fund-chain", 40, ""); err != nil {
		t.Fatal(err)
	}
	return f
}

func workflowChainConfirmation(t *testing.T, f workflowRunFixture, run TeamWorkflowRun, reference string) TeamWorkflowConfirmation {
	t.Helper()
	quote, err := f.workspace.QuoteTeamWorkflowRun(f.token, run.ID, f.generation)
	if err != nil {
		t.Fatal(err)
	}
	if quote.Pricing.Points != 8 || quote.CanvasRevision != run.CanvasRevision || (reference == "" && len(quote.ReferenceNodeIDs) != 0) || (reference != "" && (len(quote.ReferenceNodeIDs) != 1 || quote.ReferenceNodeIDs[0] != reference || quote.Pricing.ReferenceImages != 1)) {
		t.Fatalf("unexpected quote: %+v", quote)
	}
	return TeamWorkflowConfirmation{CanvasRevision: quote.CanvasRevision, ConfigRevision: quote.ConfigRevision, RateRevision: quote.Pricing.RateRevision, Points: quote.Pricing.Points, StepOperationID: run.StepOperationID}
}

func deliverWorkflowChainStep(t *testing.T, f workflowRunFixture, run TeamWorkflowRun) (TeamWorkflowRun, string) {
	t.Helper()
	data, err := base64.StdEncoding.DecodeString("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/a90AAAAASUVORK5CYII=")
	if err != nil {
		t.Fatal(err)
	}
	resource, err := f.app.ResourceService().UploadLocalFile(f.team.ID, "fixture.png", int64(len(data)), "image", 1, 1, 0, bytes.NewReader(data))
	if err != nil {
		t.Fatal(err)
	}
	assetID := "asset-" + resource.ID
	asset, _ := json.Marshal(map[string]any{"id": assetID, "kind": "image", "title": "合成结果", "coverUrl": "", "tags": []string{}, "data": map[string]any{"storageKey": "resource:" + resource.ID, "width": 1, "height": 1, "bytes": len(data), "mimeType": "image/png"}})
	if _, err := f.workspace.CreateAsset(f.token, asset); err != nil {
		t.Fatal(err)
	}
	if err := f.db.Model(&model.Task{}).Where("id = ? AND user_id = ?", run.TaskID, f.team.ID).Update("status", model.TaskStatusSucceeded).Error; err != nil {
		t.Fatal(err)
	}
	raw, err := f.workspace.Canvas(f.token, run.CanvasID)
	if err != nil {
		t.Fatal(err)
	}
	var doc struct {
		Revision int64            `json:"revision"`
		Nodes    []map[string]any `json:"nodes"`
	}
	if err := json.Unmarshal(raw, &doc); err != nil {
		t.Fatal(err)
	}
	for _, node := range doc.Nodes {
		if node["id"] == run.CanvasNodeID {
			metadata := node["metadata"].(map[string]any)
			metadata["storageKey"], metadata["assetId"] = "resource:"+resource.ID, assetID
			metadata["status"], metadata["taskStatus"] = "success", "succeeded"
		}
	}
	patch, _ := json.Marshal(map[string]any{"nodes": doc.Nodes})
	if _, _, err := f.workspace.CommitCanvas(f.token, run.CanvasID, doc.Revision, patch); err != nil {
		t.Fatal(err)
	}
	f.tasks.outputs = []model.TaskOutput{{OutputIndex: 0, MediaType: "image", ResourceID: resource.ID, TargetBinding: &model.TaskOutputTarget{NodeID: run.CanvasNodeID}}}
	run, err = f.workspace.GetTeamWorkflowRun(f.token, run.ID, f.generation)
	if err != nil {
		t.Fatal(err)
	}
	return run, resource.ID
}

func TestTeamWorkflowChainConfirmsEachReferencedImage(t *testing.T) {
	f := newWorkflowChainFixture(t)
	run := f.start(t)
	if run.Status != "waiting_confirmation" || run.StepCount != 2 || run.StepIndex != 0 || len(run.Steps) != 2 || run.StepOperationID == "" || f.count(t, &model.Task{}) != 0 {
		t.Fatalf("unexpected initial chain: %+v", run)
	}
	first := workflowChainConfirmation(t, f, run, "")
	missing := first
	missing.StepOperationID = ""
	if _, err := f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, missing, f.generation); !errors.Is(err, ErrInvalid) {
		t.Fatalf("confirmation without step identity: %v", err)
	}
	var err error
	run, err = f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, first, f.generation)
	if err != nil || run.Status != "running" || run.TaskID == "" {
		t.Fatalf("first admission: %+v %v", run, err)
	}
	firstTask := run.TaskID
	if replay, err := f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, first, f.generation); err != nil || replay.TaskID != firstTask || f.count(t, &model.Task{}) != 1 {
		t.Fatalf("first replay: %+v %v", replay, err)
	}
	run, firstResource := deliverWorkflowChainStep(t, f, run)
	if run.Status != "waiting_next" || run.Steps[0].Status != "succeeded" || run.Steps[0].ResourceID != firstResource || run.Steps[1].Status != "pending" || f.count(t, &model.TeamGenerationCharge{}) != 1 {
		t.Fatalf("first delivery: %+v", run)
	}
	if _, err := f.workspace.PrepareNextTeamWorkflowStep(f.viewer, run.ID, first.StepOperationID); !errors.Is(err, ErrForbidden) {
		t.Fatalf("viewer advanced: %v", err)
	}
	if _, err := f.workspace.PrepareNextTeamWorkflowStep(f.other, run.ID, first.StepOperationID); !errors.Is(err, ErrForbidden) {
		t.Fatalf("other member advanced: %v", err)
	}
	run, err = f.workspace.PrepareNextTeamWorkflowStep(f.token, run.ID, first.StepOperationID)
	if err != nil || run.Status != "waiting_confirmation" || run.StepIndex != 1 || run.ReferenceNodeID != "slot-first" || run.ReferenceResourceID != firstResource || run.StepOperationID == first.StepOperationID {
		t.Fatalf("prepare second: %+v %v", run, err)
	}
	if again, err := f.workspace.PrepareNextTeamWorkflowStep(f.token, run.ID, first.StepOperationID); err != nil || again.StepOperationID != run.StepOperationID || f.count(t, &model.Task{}) != 1 {
		t.Fatalf("prepare replay: %+v %v", again, err)
	}
	if again, err := f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, first, f.generation); err != nil || again.StepOperationID != run.StepOperationID || f.count(t, &model.Task{}) != 1 {
		t.Fatalf("old confirmation replay: %+v %v", again, err)
	}
	second := workflowChainConfirmation(t, f, run, "slot-first")
	run, err = f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, second, f.generation)
	if err != nil || run.Status != "running" || run.TaskID == "" || run.TaskID == firstTask {
		t.Fatalf("second admission: %+v %v", run, err)
	}
	var task model.Task
	if err := f.db.Where("id = ? AND user_id = ?", run.TaskID, f.team.ID).First(&task).Error; err != nil {
		t.Fatal(err)
	}
	var input struct{ model.TeamMediaReferences }
	if err := json.Unmarshal([]byte(task.InputJSON), &input); err != nil || len(input.Images) != 1 || input.Images[0].StorageKey != "resource:"+firstResource {
		t.Fatalf("second task did not use original first output: %+v %v", input, err)
	}
	run, secondResource := deliverWorkflowChainStep(t, f, run)
	if run.Status != "succeeded" || len(run.Outputs) != 1 || run.Outputs[0].ResourceID != secondResource || run.Steps[0].TaskID != firstTask || run.Steps[1].TaskID != task.ID || f.count(t, &model.TeamGenerationCharge{}) != 2 || f.count(t, &model.CanvasWorkflowRun{}) != 0 {
		t.Fatalf("chain completion: %+v", run)
	}
	account, err := f.service.PointAccount(f.team.ID, f.owner)
	if err != nil || account.Account.Balance != 24 {
		t.Fatalf("chain balance: %+v %v", account.Account, err)
	}
}

func threeStepWorkflowFixture(t *testing.T) workflowRunFixture {
	t.Helper()
	f := newWorkflowChainFixture(t)
	definition := f.template.Definition
	definition.Nodes = append(definition.Nodes, cw.Node{ID: "third", Title: "第三张", Role: "operation", MediaType: "image", OperationID: "generate.image", OperationVersion: 1, Config: map[string]any{"modelOption": "fixture::image", "prompt": "参考第二张继续生成", "size": "1024x1024", "quality": "standard"}})
	definition.Edges = append(definition.Edges, cw.Edge{From: "second", To: "third", FromPort: "output", ToPort: "referenceImages"})
	definition.OutputNodeIDs = []string{"third"}
	template, err := f.workspace.CreateWorkflow(f.token, cw.CreateRequest{Name: "合成三图", Definition: definition}, workflowRunCatalog{})
	if err != nil {
		t.Fatal(err)
	}
	nodes := []any{
		map[string]any{"id": "frame", "type": "reusable-workflow"},
		map[string]any{"id": "instance", "type": "workflow-control", "parentId": "frame", "metadata": map[string]any{"reusableWorkflow": map[string]any{"templateId": template.ID, "templateRevision": template.Revision, "definition": template.Definition}}},
	}
	for _, id := range []string{"first", "second", "third"} {
		nodes = append(nodes, map[string]any{"id": "slot-" + id, "type": "image", "parentId": "frame", "metadata": map[string]any{"workflowSlot": map[string]any{"instanceId": "instance", "nodeId": id, "role": "operation", "mediaType": "image"}}})
	}
	doc, _ := json.Marshal(map[string]any{"id": "three-canvas", "revision": 0, "title": "三步画布", "nodes": nodes, "connections": []any{
		map[string]any{"id": "edge1", "fromNodeId": "slot-first", "toNodeId": "slot-second"},
		map[string]any{"id": "edge2", "fromNodeId": "slot-second", "toNodeId": "slot-third"},
	}})
	canvas, err := f.workspace.CreateCanvas(f.token, doc)
	if err != nil {
		t.Fatal(err)
	}
	f.template = template
	f.request = TeamWorkflowStart{CanvasID: canvas.ID, InstanceID: "instance", CanvasRevision: canvas.Revision, TemplateRevision: template.Revision, ClientOperationID: "three-intent"}
	return f
}

func TestTeamWorkflowChainThreeSequentialImages(t *testing.T) {
	f := threeStepWorkflowFixture(t)
	var err error
	run := f.start(t)
	for i, previous := range []string{"", "slot-first", "slot-second"} {
		if run.StepIndex != i || run.StepCount != 3 {
			t.Fatalf("wrong step: %+v", run)
		}
		confirmation := workflowChainConfirmation(t, f, run, previous)
		run, err = f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, confirmation, f.generation)
		if err != nil || run.Status != "running" {
			t.Fatalf("step %d admission: %+v %v", i, run, err)
		}
		run, _ = deliverWorkflowChainStep(t, f, run)
		if i < 2 {
			if run.Status != "waiting_next" {
				t.Fatalf("step %d did not wait: %+v", i, run)
			}
			run, err = f.workspace.PrepareNextTeamWorkflowStep(f.token, run.ID, confirmation.StepOperationID)
			if err != nil {
				t.Fatal(err)
			}
		} else if run.Status != "succeeded" || len(run.Outputs) != 1 || run.Outputs[0].NodeID != "third" {
			t.Fatalf("three-step completion: %+v", run)
		}
	}
	if f.count(t, &model.Task{}) != 3 || f.count(t, &model.TeamGenerationCharge{}) != 3 {
		t.Fatal("three steps did not create exactly three team tasks and charges")
	}
}

func TestTeamWorkflowChainRejectsChangedReferencesAndCanvas(t *testing.T) {
	for _, stage := range []string{"resource-before-next", "resource-before-confirm", "role-before-confirm", "foreign-reference", "canvas-changed", "cancel"} {
		t.Run(stage, func(t *testing.T) {
			f := newWorkflowChainFixture(t)
			run := f.start(t)
			first := workflowChainConfirmation(t, f, run, "")
			var err error
			run, err = f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, first, f.generation)
			if err != nil {
				t.Fatal(err)
			}
			run, resource := deliverWorkflowChainStep(t, f, run)
			if run.Status != "waiting_next" {
				t.Fatalf("unexpected state: %+v", run)
			}
			if stage == "cancel" {
				run, err = f.workspace.CancelTeamWorkflowRun(context.Background(), f.token, run.ID, f.generation)
				if err != nil || run.Status != "cancelled" {
					t.Fatalf("cancel: %+v %v", run, err)
				}
				if _, err := f.workspace.PrepareNextTeamWorkflowStep(f.token, run.ID, first.StepOperationID); err == nil {
					t.Fatal("cancelled chain advanced")
				}
			} else if stage == "resource-before-confirm" || stage == "role-before-confirm" {
				run, err = f.workspace.PrepareNextTeamWorkflowStep(f.token, run.ID, first.StepOperationID)
				if err != nil {
					t.Fatal(err)
				}
				confirmation := workflowChainConfirmation(t, f, run, "slot-first")
				expected := ErrGenerationChanged
				if stage == "role-before-confirm" {
					err = f.service.UpdateMember(f.team.ID, f.member.ID, f.owner, RoleViewer, nil)
					expected = ErrForbidden
				} else {
					err = f.db.Model(&model.Resource{}).Where("id = ?", resource).Update("e_tag", "changed").Error
				}
				if err != nil {
					t.Fatal(err)
				}
				if _, err := f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, confirmation, f.generation); !errors.Is(err, expected) {
					t.Fatalf("%s confirmed: %v", stage, err)
				}
			} else {
				switch stage {
				case "resource-before-next":
					err = f.db.Model(&model.Resource{}).Where("id = ?", resource).Update("e_tag", "changed").Error
				case "foreign-reference":
					err = f.db.Model(&model.Resource{}).Where("id = ?", resource).Update("user_id", "foreign-team").Error
				case "canvas-changed":
					raw, readErr := f.workspace.Canvas(f.token, run.CanvasID)
					if readErr != nil {
						t.Fatal(readErr)
					}
					var header struct {
						Revision int64 `json:"revision"`
					}
					if json.Unmarshal(raw, &header) != nil {
						t.Fatal("invalid fixture canvas")
					}
					_, _, err = f.workspace.CommitCanvas(f.token, run.CanvasID, header.Revision, json.RawMessage(`{"title":"并发修改"}`))
				}
				if err != nil {
					t.Fatal(err)
				}
				if _, err := f.workspace.PrepareNextTeamWorkflowStep(f.token, run.ID, first.StepOperationID); !errors.Is(err, ErrGenerationChanged) {
					t.Fatalf("%s advanced: %v", stage, err)
				}
			}
			if got := f.count(t, &model.TeamGenerationCharge{}); got != 1 {
				t.Fatalf("%s created %d charges", stage, got)
			}
		})
	}
}

func TestTeamWorkflowChainRejectsUnsupportedGraphs(t *testing.T) {
	f := newWorkflowChainFixture(t)
	for name, mutate := range map[string]func(*cw.Definition){
		"dynamic prompt":     func(d *cw.Definition) { d.Nodes[1].Config["prompt"] = "引用 @图片1" },
		"unknown parameter":  func(d *cw.Definition) { d.Nodes[1].Config["seed"] = float64(4) },
		"source task":        func(d *cw.Definition) { d.Nodes[1].SourceTaskID = "other-task" },
		"duplicate output":   func(d *cw.Definition) { d.OutputNodeIDs = []string{"first", "first"} },
		"non-reference edge": func(d *cw.Definition) { d.Edges[0].ToPort = "prompt" },
		"cycle": func(d *cw.Definition) {
			d.Edges = append(d.Edges, cw.Edge{From: "second", To: "first", FromPort: "output", ToPort: "referenceImages"})
		},
	} {
		t.Run(name, func(t *testing.T) {
			encoded, _ := json.Marshal(f.template.Definition)
			var definition cw.Definition
			if err := json.Unmarshal(encoded, &definition); err != nil {
				t.Fatal(err)
			}
			mutate(&definition)
			if _, err := teamWorkflowImageGraph(definition); err == nil {
				t.Fatal("unsupported graph was accepted")
			}
		})
	}
}

func TestTeamWorkflowChainRejectsReferenceChangeAtAdmission(t *testing.T) {
	f := newWorkflowChainFixture(t)
	run := f.start(t)
	first := workflowChainConfirmation(t, f, run, "")
	run, err := f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, first, f.generation)
	if err != nil {
		t.Fatal(err)
	}
	run, resource := deliverWorkflowChainStep(t, f, run)
	run, err = f.workspace.PrepareNextTeamWorkflowStep(f.token, run.ID, first.StepOperationID)
	if err != nil {
		t.Fatal(err)
	}
	second := workflowChainConfirmation(t, f, run, "slot-first")
	var row model.TeamCanvasWorkflowRun
	if err := f.db.First(&row, "id = ?", run.ID).Error; err != nil {
		t.Fatal(err)
	}
	if err := f.db.Model(&model.Resource{}).Where("id = ?", resource).Update("e_tag", "changed-at-admission").Error; err != nil {
		t.Fatal(err)
	}
	request := GenerationRequest{OperationID: row.StepOperationID, CanvasID: row.CanvasID, NodeID: row.CanvasNodeID, CanvasRevision: row.CanvasRevision, ConfigRevision: second.ConfigRevision, RateRevision: second.RateRevision}
	if err := f.workspace.submitWorkflowChainStep(f.generation, f.token, row, second, request); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("changed resource admitted: %v", err)
	}
	if f.count(t, &model.Task{}) != 1 || f.count(t, &model.TeamGenerationCharge{}) != 1 {
		t.Fatal("changed resource created a second task or charge")
	}
}

func TestTeamWorkflowChainReferenceChangeAfterAdmissionDoesNotRepurchase(t *testing.T) {
	f := newWorkflowChainFixture(t)
	run := f.start(t)
	first := workflowChainConfirmation(t, f, run, "")
	run, err := f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, first, f.generation)
	if err != nil {
		t.Fatal(err)
	}
	run, resource := deliverWorkflowChainStep(t, f, run)
	run, err = f.workspace.PrepareNextTeamWorkflowStep(f.token, run.ID, first.StepOperationID)
	if err != nil {
		t.Fatal(err)
	}
	second := workflowChainConfirmation(t, f, run, "slot-first")
	run, err = f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, second, f.generation)
	if err != nil || run.Status != "running" || run.TaskID == "" || run.ChargeID == "" {
		t.Fatalf("second admission: %+v %v", run, err)
	}
	taskID, chargeID := run.TaskID, run.ChargeID
	if err := f.db.Model(&model.Resource{}).Where("id = ?", resource).Update("e_tag", "changed-after-admission").Error; err != nil {
		t.Fatal(err)
	}
	restarted := NewCanvasWorkspace(f.db, f.app.CanvasService(), f.app.ResourceService(), f.app)
	for _, action := range []func() (TeamWorkflowRun, error){
		func() (TeamWorkflowRun, error) { return restarted.GetTeamWorkflowRun(f.token, run.ID, f.generation) },
		func() (TeamWorkflowRun, error) {
			return restarted.ConfirmTeamWorkflowRun(f.token, run.ID, second, f.generation)
		},
	} {
		view, err := action()
		if err != nil || view.TaskID != taskID || view.ChargeID != chargeID || f.count(t, &model.Task{}) != 2 || f.count(t, &model.TeamGenerationCharge{}) != 2 {
			t.Fatalf("reference change triggered another admission: %+v %v", view, err)
		}
	}
	if _, err := restarted.RecoverTeamWorkflowDelivery(context.Background(), f.token, run.ID, f.generation); !errors.Is(err, ErrGenerationReview) {
		t.Fatalf("running task delivery recovery: %v", err)
	}
	if f.count(t, &model.Task{}) != 2 || f.count(t, &model.TeamGenerationCharge{}) != 2 {
		t.Fatal("delivery recovery created another task or charge")
	}
}

func TestTeamWorkflowChainRecoveryAndPermissionChanges(t *testing.T) {
	f := newWorkflowChainFixture(t)
	_, admin := workflowRunMember(t, f.service, f.team.ID, f.owner, "chain-admin", RoleAdmin)
	otherTeam, err := f.service.Create("owner", "其他团队")
	if err != nil {
		t.Fatal(err)
	}
	_, outsider := workflowRunMember(t, f.service, otherTeam.ID, f.owner, "chain-outsider", RoleEditor)
	run := f.start(t)
	first := workflowChainConfirmation(t, f, run, "")
	run, err = f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, first, f.generation)
	if err != nil {
		t.Fatal(err)
	}
	run, _ = deliverWorkflowChainStep(t, f, run)
	restarted := NewCanvasWorkspace(f.db, f.app.CanvasService(), f.app.ResourceService(), f.app)
	generation := NewGeneration(f.db, f.app, f.tasks)
	missing, err := restarted.FindTeamWorkflowRun(outsider, run.CanvasID, run.InstanceID, generation)
	if err != nil || missing != nil {
		t.Fatalf("other team found chain: %+v %v", missing, err)
	}
	found, err := restarted.FindTeamWorkflowRun(f.viewer, run.CanvasID, run.InstanceID, generation)
	if err != nil || found == nil || found.Status != "waiting_next" || found.Steps[0].TaskID != run.TaskID {
		t.Fatalf("restart lost original step: %+v %v", found, err)
	}
	if err := f.service.UpdateMember(f.team.ID, f.member.ID, f.owner, RoleViewer, nil); err != nil {
		t.Fatal(err)
	}
	if _, err := restarted.PrepareNextTeamWorkflowStep(f.token, run.ID, first.StepOperationID); !errors.Is(err, ErrForbidden) {
		t.Fatalf("downgraded member advanced: %v", err)
	}
	cancelled, err := restarted.CancelTeamWorkflowRun(context.Background(), admin, run.ID, generation)
	if err != nil || cancelled.Status != "cancelled" || f.count(t, &model.Task{}) != 1 || f.count(t, &model.TeamGenerationCharge{}) != 1 {
		t.Fatalf("admin cancellation: %+v %v", cancelled, err)
	}
}

func TestTeamWorkflowChainUnknownAndConcurrentConfirmation(t *testing.T) {
	t.Run("unknown receipt", func(t *testing.T) {
		f := newWorkflowChainFixture(t)
		run := f.start(t)
		confirmation := workflowChainConfirmation(t, f, run, "")
		updates := map[string]any{"status": "submitting", "confirmed_points": confirmation.Points, "config_revision": confirmation.ConfigRevision, "rate_revision": confirmation.RateRevision}
		if err := f.db.Model(&model.TeamCanvasWorkflowRun{}).Where("id = ?", run.ID).Updates(updates).Error; err != nil {
			t.Fatal(err)
		}
		if err := f.db.Model(&model.TeamCanvasWorkflowRunStep{}).Where("run_id = ? AND sequence = ?", run.ID, 0).Updates(updates).Error; err != nil {
			t.Fatal(err)
		}
		restarted := NewCanvasWorkspace(f.db, f.app.CanvasService(), f.app.ResourceService(), f.app)
		for _, action := range []func() (TeamWorkflowRun, error){
			func() (TeamWorkflowRun, error) { return restarted.GetTeamWorkflowRun(f.token, run.ID, f.generation) },
			func() (TeamWorkflowRun, error) {
				return restarted.ConfirmTeamWorkflowRun(f.token, run.ID, confirmation, f.generation)
			},
			func() (TeamWorkflowRun, error) {
				return restarted.CancelTeamWorkflowRun(context.Background(), f.token, run.ID, f.generation)
			},
			func() (TeamWorkflowRun, error) {
				return restarted.RecoverTeamWorkflowDelivery(context.Background(), f.token, run.ID, f.generation)
			},
		} {
			view, err := action()
			if err != nil || view.Status != "checking" || f.count(t, &model.Task{}) != 0 || f.count(t, &model.TeamGenerationCharge{}) != 0 {
				t.Fatalf("unknown receipt triggered admission: %+v %v", view, err)
			}
		}
	})
	t.Run("concurrent confirmation", func(t *testing.T) {
		f := newWorkflowChainFixture(t)
		run := f.start(t)
		confirmation := workflowChainConfirmation(t, f, run, "")
		var wg sync.WaitGroup
		results := make(chan error, 2)
		for i := 0; i < 2; i++ {
			wg.Add(1)
			go func() {
				defer wg.Done()
				_, err := f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, confirmation, f.generation)
				results <- err
			}()
		}
		wg.Wait()
		close(results)
		for err := range results {
			if err != nil {
				t.Fatalf("concurrent confirmation: %v", err)
			}
		}
		if f.count(t, &model.Task{}) != 1 || f.count(t, &model.TeamGenerationCharge{}) != 1 {
			t.Fatal("concurrent confirmation created duplicate purchases")
		}
	})
}

func TestTeamWorkflowChainSendFenceAfterAdmission(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
	for _, scenario := range []string{"bytes", "metadata", "foreign", "timeout", "inflight"} {
		t.Run(scenario, func(t *testing.T) {
			var posts atomic.Int32
			var releaseOnce sync.Once
			entered, release := make(chan struct{}), make(chan struct{})
			defer releaseOnce.Do(func() { close(release) })
			upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				posts.Add(1)
				_, _ = io.Copy(io.Discard, r.Body)
				if scenario == "inflight" {
					close(entered)
					<-release
				}
				w.WriteHeader(http.StatusGatewayTimeout)
			}))
			t.Cleanup(upstream.Close)
			f := newWorkflowChainFixture(t)
			config, _ := json.Marshal(map[string]any{"imageModel": "fixture::image", "channels": []any{map[string]any{"id": "fixture", "enabled": true, "baseUrl": upstream.URL + "/v1", "apiKey": "fixture", "models": []string{"image"}, "modelProfiles": []any{map[string]any{"model": "image", "capability": "image", "protocol": "openai-image"}}}}})
			if err := f.app.SaveLocalModelConfig(config); err != nil {
				t.Fatal(err)
			}
			run := f.start(t)
			first := workflowChainConfirmation(t, f, run, "")
			run, err = f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, first, f.generation)
			if err != nil {
				t.Fatal(err)
			}
			run, resourceID := deliverWorkflowChainStep(t, f, run)
			run, err = f.workspace.PrepareNextTeamWorkflowStep(f.token, run.ID, first.StepOperationID)
			if err != nil {
				t.Fatal(err)
			}
			f.generation = NewGeneration(f.db, f.app, f.app.TaskService())
			second := workflowChainConfirmation(t, f, run, "slot-first")
			run, err = f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, second, f.generation)
			if err != nil || run.TaskID == "" || run.ChargeID == "" {
				t.Fatalf("second admission: %+v %v", run, err)
			}
			taskID, chargeID := run.TaskID, run.ChargeID
			switch scenario {
			case "bytes":
				var resource model.Resource
				if err := f.db.First(&resource, "id = ?", resourceID).Error; err != nil {
					t.Fatal(err)
				}
				_, source, err := f.app.ResourceService().Open(f.team.ID, resourceID)
				if err != nil {
					t.Fatal(err)
				}
				data, err := io.ReadAll(source)
				_ = source.Close()
				if err != nil || len(data) == 0 {
					t.Fatal("fixture image could not be read")
				}
				data[len(data)-1] ^= 1
				if _, err := f.app.ResourceService().WriteObject(&resource, "fixture.png", bytes.NewReader(data)); err != nil {
					t.Fatal(err)
				}
			case "metadata":
				if err := f.db.Model(&model.Resource{}).Where("id = ?", resourceID).Update("e_tag", "changed-after-admission").Error; err != nil {
					t.Fatal(err)
				}
			case "foreign":
				if err := f.db.Model(&model.Resource{}).Where("id = ?", resourceID).Update("user_id", "other-team").Error; err != nil {
					t.Fatal(err)
				}
			}
			f.app.StartWorker()
			t.Cleanup(func() {
				ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
				defer cancel()
				_ = f.app.StopWorker(ctx)
			})
			if scenario == "inflight" {
				select {
				case <-entered:
				case <-time.After(15 * time.Second):
					t.Fatal("original request did not reach the fake upstream")
				}
				if err := f.db.Model(&model.Resource{}).Where("id = ?", resourceID).Update("e_tag", "changed-in-flight").Error; err != nil {
					t.Fatal(err)
				}
				if _, err := f.service.ResolveGeneration(f.team.ID, chargeID, f.owner, "refunded", "fixture review"); !errors.Is(err, ErrGenerationReview) {
					t.Fatalf("in-flight submission was refunded: %v", err)
				}
				if _, err := f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, second, f.generation); err != nil || posts.Load() != 1 {
					t.Fatalf("in-flight confirmation was repeated: %v", err)
				}
				releaseOnce.Do(func() { close(release) })
			}
			deadline := time.After(20 * time.Second)
			ticker := time.NewTicker(100 * time.Millisecond)
			defer ticker.Stop()
			var stored model.Task
			for {
				if err := f.db.First(&stored, "id = ?", taskID).Error; err != nil {
					t.Fatal(err)
				}
				if stored.Status == model.TaskStatusFailed || stored.Status == model.TaskStatusCancelled {
					break
				}
				select {
				case <-ticker.C:
				case <-deadline:
					t.Fatalf("task did not finish: status=%s stage=%s", stored.Status, stored.Stage)
				}
			}
			wantPosts := int32(0)
			if scenario == "timeout" || scenario == "inflight" {
				wantPosts = 1
			}
			if posts.Load() != wantPosts {
				t.Fatalf("unexpected paid requests: %d", posts.Load())
			}
			status, err := f.generation.Status(f.token, chargeID)
			if err != nil || status.Charge.TaskID != taskID || status.Charge.Status == "settled" {
				t.Fatalf("wrong original charge after failure: %+v %v", status, err)
			}
			if scenario == "timeout" || scenario == "inflight" {
				if status.Charge.Status != "reserved" || stored.Stage != "submission_unknown" {
					t.Fatalf("unknown submission was not preserved: task=%s charge=%s", stored.Stage, status.Charge.Status)
				}
				if _, err := f.service.ResolveGeneration(f.team.ID, chargeID, f.owner, "refunded", "fixture review"); !errors.Is(err, ErrGenerationReview) {
					t.Fatalf("unknown submission was refunded: %v", err)
				}
			}
			for i := 0; i < 2; i++ {
				_, _ = f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, second, f.generation)
				ctx, cancel := context.WithTimeout(localtask.WithManualRecovery(context.Background()), 3*time.Second)
				_, _ = f.app.TaskService().RecoverTask(ctx, f.team.ID, taskID)
				cancel()
			}
			if posts.Load() != wantPosts || f.count(t, &model.Task{}) != 2 || f.count(t, &model.TeamGenerationCharge{}) != 2 {
				t.Fatalf("recovery repeated a submission: posts=%d", posts.Load())
			}
		})
	}
}

func TestTeamWorkflowChainFakeUpstreamDeliversReference(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
	picture, _ := base64.StdEncoding.DecodeString("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/a90AAAAASUVORK5CYII=")
	requests := make(chan error, 2)
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		var failure error
		switch r.URL.Path {
		case "/v1/images/generations":
			var body map[string]any
			if json.NewDecoder(r.Body).Decode(&body) != nil || body["prompt"] != "第一张合成图" || body["model"] != "image" {
				failure = errors.New("unexpected first image request")
			}
		case "/v1/images/edits":
			if err := r.ParseMultipartForm(1 << 20); err != nil {
				failure = err
			} else if files := r.MultipartForm.File["image"]; len(files) != 1 {
				failure = errors.New("missing original image reference")
			} else {
				file, err := files[0].Open()
				if err != nil {
					failure = err
				} else {
					data, readErr := io.ReadAll(file)
					_ = file.Close()
					if readErr != nil || !bytes.Equal(data, picture) || r.FormValue("prompt") != "参考第一张继续生成" {
						failure = errors.New("second step used the wrong image or prompt")
					}
				}
			}
		default:
			failure = fmt.Errorf("unexpected fake upstream path %s", r.URL.Path)
		}
		requests <- failure
		if failure != nil {
			w.WriteHeader(http.StatusBadRequest)
			return
		}
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{"data":[{"b64_json":"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/a90AAAAASUVORK5CYII="}]}`))
	}))
	t.Cleanup(upstream.Close)
	f := newWorkflowChainFixture(t)
	config, _ := json.Marshal(map[string]any{"imageModel": "fixture::image", "channels": []any{map[string]any{"id": "fixture", "enabled": true, "baseUrl": upstream.URL + "/v1", "apiKey": "fixture", "models": []string{"image"}, "modelProfiles": []any{map[string]any{"model": "image", "capability": "image", "protocol": "openai-image"}}}}})
	if err := f.app.SaveLocalModelConfig(config); err != nil {
		t.Fatal(err)
	}
	f.generation = NewGeneration(f.db, f.app, f.app.TaskService())
	run := f.start(t)
	first := workflowChainConfirmation(t, f, run, "")
	run, err = f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, first, f.generation)
	if err != nil {
		t.Fatal(err)
	}
	f.app.StartWorker()
	t.Cleanup(func() {
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		_ = f.app.StopWorker(ctx)
	})
	wait := func(status string) TeamWorkflowRun {
		t.Helper()
		deadline := time.After(20 * time.Second)
		ticker := time.NewTicker(100 * time.Millisecond)
		defer ticker.Stop()
		for {
			view, err := f.workspace.GetTeamWorkflowRun(f.token, run.ID, f.generation)
			if err == nil && view.Status == status {
				return view
			}
			if err != nil || view.Status == "failed" || view.Status == "cancelled" {
				t.Fatalf("unexpected chain state: %+v %v", view, err)
			}
			select {
			case <-ticker.C:
			case <-deadline:
				t.Fatalf("chain did not reach %s: %+v", status, view)
			}
		}
	}
	run = wait("waiting_next")
	if len(run.Steps) != 2 || run.Steps[0].ResourceID == "" || f.count(t, &model.TeamGenerationCharge{}) != 1 {
		t.Fatalf("first fake delivery: %+v", run)
	}
	run, err = f.workspace.PrepareNextTeamWorkflowStep(f.token, run.ID, first.StepOperationID)
	if err != nil {
		t.Fatal(err)
	}
	second := workflowChainConfirmation(t, f, run, "slot-first")
	run, err = f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, second, f.generation)
	if err != nil {
		t.Fatal(err)
	}
	run = wait("succeeded")
	for i := 0; i < 2; i++ {
		select {
		case err := <-requests:
			if err != nil {
				t.Fatal(err)
			}
		default:
			t.Fatal("missing fake upstream request")
		}
	}
	if len(run.Outputs) != 1 || run.Outputs[0].ResourceID == "" || f.count(t, &model.TeamGenerationCharge{}) != 2 || f.count(t, &model.CanvasWorkflowRun{}) != 0 {
		t.Fatalf("final fake delivery: %+v", run)
	}
}
