package team

import (
	"bytes"
	"context"
	"encoding/base64"
	"encoding/json"
	"errors"
	"image"
	"image/color"
	"image/png"
	"io"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"reflect"
	"sync"
	"testing"
	"time"

	cw "infinite-canvas/backend/internal/canvasworkflow"
	"infinite-canvas/backend/internal/model"
)

func mixedWorkflowFixture(t *testing.T, textTarget ...string) workflowRunFixture {
	t.Helper()
	f := newWorkflowMultiReferenceFixture(t)
	target := "first"
	if len(textTarget) > 0 {
		target = textTarget[0]
	}
	image := func(id, prompt string) cw.Node {
		if id == target {
			prompt = "描绘 @[node:words]"
		}
		return cw.Node{ID: id, Title: id, Role: "operation", MediaType: "image", OperationID: "generate.image", OperationVersion: 1, Config: map[string]any{"modelOption": "fixture::image", "prompt": prompt, "size": "1024x1024", "quality": "standard"}}
	}
	definition := cw.Definition{Version: 1, Nodes: []cw.Node{
		{ID: "words", Title: "文本输入", Role: "input", MediaType: "text"},
		image("first", "首张生成"), image("independent", "独立生成"), image("final", "融合两张参考图"),
	}, Edges: []cw.Edge{
		{From: "words", To: target, FromPort: "output", ToPort: "prompt"},
		{From: "first", To: "final", FromPort: "output", ToPort: "referenceImages", Order: 1},
		{From: "independent", To: "final", FromPort: "output", ToPort: "referenceImages", Order: 0},
	}, OutputNodeIDs: []string{"final"}}
	template, err := f.workspace.CreateWorkflow(f.token, cw.CreateRequest{Name: "文本与多图", Definition: definition}, workflowRunCatalog{})
	if err != nil {
		t.Fatal(err)
	}
	nodes := []any{
		map[string]any{"id": "frame", "type": "reusable-workflow"},
		map[string]any{"id": "instance", "type": "workflow-control", "parentId": "frame", "metadata": map[string]any{"reusableWorkflow": map[string]any{"templateId": template.ID, "templateRevision": template.Revision, "definition": template.Definition}}},
		map[string]any{"id": "slot-words", "type": "text", "parentId": "frame", "metadata": map[string]any{"content": "灯下的红伞", "workflowSlot": map[string]any{"instanceId": "instance", "nodeId": "words", "role": "input", "mediaType": "text"}}},
	}
	for _, id := range []string{"first", "independent", "final"} {
		nodes = append(nodes, map[string]any{"id": "slot-" + id, "type": "image", "parentId": "frame", "metadata": map[string]any{"workflowSlot": map[string]any{"instanceId": "instance", "nodeId": id, "role": "operation", "mediaType": "image"}}})
	}
	document, _ := json.Marshal(map[string]any{"id": "mixed-canvas", "revision": 0, "title": "文本和多图画布", "nodes": nodes, "connections": []any{
		map[string]any{"id": "text-target", "fromNodeId": "slot-words", "toNodeId": "slot-" + target},
		map[string]any{"id": "first-final", "fromNodeId": "slot-first", "toNodeId": "slot-final"},
		map[string]any{"id": "independent-final", "fromNodeId": "slot-independent", "toNodeId": "slot-final"},
	}})
	canvas, err := f.workspace.CreateCanvas(f.token, document)
	if err != nil {
		t.Fatal(err)
	}
	f.template = template
	f.request = TeamWorkflowStart{CanvasID: canvas.ID, InstanceID: "instance", CanvasRevision: canvas.Revision, TemplateRevision: template.Revision, ClientOperationID: "mixed-intent"}
	return f
}

func TestTeamWorkflowMixedTextGraphCanTargetLaterStep(t *testing.T) {
	f := mixedWorkflowFixture(t, "independent")
	run := f.start(t)
	first := workflowChainConfirmation(t, f, run, "")
	run, err := f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, first, f.generation)
	if err != nil {
		t.Fatal(err)
	}
	run, _ = deliverWorkflowChainStep(t, f, run)
	run, err = f.workspace.PrepareNextTeamWorkflowStep(f.token, run.ID, first.StepOperationID)
	if err != nil || run.Steps[run.StepIndex].NodeID != "independent" {
		t.Fatalf("later text step was not prepared: %+v %v", run, err)
	}
	second := workflowChainConfirmation(t, f, run, "")
	run, err = f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, second, f.generation)
	if err != nil {
		t.Fatal(err)
	}
	var task model.Task
	if err := f.db.First(&task, "id = ?", run.TaskID).Error; err != nil {
		t.Fatal(err)
	}
	var input struct {
		Prompt string `json:"prompt"`
	}
	if err := json.Unmarshal([]byte(task.InputJSON), &input); err != nil || input.Prompt != "描绘 灯下的红伞" {
		t.Fatalf("later step did not use the frozen input: %+v %v", input, err)
	}
}

func TestTeamWorkflowMixedTextAndReferencesReachSameStep(t *testing.T) {
	f := mixedWorkflowFixture(t, "final")
	run := f.start(t)
	for range 2 {
		confirmation := workflowChainConfirmation(t, f, run, "")
		var err error
		run, err = f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, confirmation, f.generation)
		if err != nil {
			t.Fatal(err)
		}
		run, _ = deliverWorkflowChainStep(t, f, run)
		run, err = f.workspace.PrepareNextTeamWorkflowStep(f.token, run.ID, confirmation.StepOperationID)
		if err != nil {
			t.Fatal(err)
		}
	}
	quote, err := f.workspace.QuoteTeamWorkflowRun(f.token, run.ID, f.generation)
	if err != nil || quote.Pricing.Points != 12 || !reflect.DeepEqual(quote.ReferenceNodeIDs, []string{"slot-independent", "slot-first"}) {
		t.Fatalf("mixed final quote: %+v %v", quote, err)
	}
	confirmation := TeamWorkflowConfirmation{CanvasRevision: quote.CanvasRevision, ConfigRevision: quote.ConfigRevision, RateRevision: quote.Pricing.RateRevision, Points: quote.Pricing.Points, StepOperationID: run.StepOperationID}
	run, err = f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, confirmation, f.generation)
	if err != nil {
		t.Fatal(err)
	}
	var task model.Task
	if err := f.db.First(&task, "id = ?", run.TaskID).Error; err != nil {
		t.Fatal(err)
	}
	var input struct {
		Prompt string `json:"prompt"`
	}
	if err := json.Unmarshal([]byte(task.InputJSON), &input); err != nil || input.Prompt != "描绘 灯下的红伞" {
		t.Fatalf("final task lost the frozen text: %+v %v", input, err)
	}
}

func mixedWorkflowSetText(t *testing.T, f workflowRunFixture, value string) {
	t.Helper()
	raw, err := f.workspace.Canvas(f.token, f.request.CanvasID)
	if err != nil {
		t.Fatal(err)
	}
	var document struct {
		Revision int64            `json:"revision"`
		Nodes    []map[string]any `json:"nodes"`
	}
	if err := json.Unmarshal(raw, &document); err != nil {
		t.Fatal(err)
	}
	for _, node := range document.Nodes {
		if node["id"] == "slot-words" {
			node["metadata"].(map[string]any)["content"] = value
		}
	}
	patch, _ := json.Marshal(map[string]any{"nodes": document.Nodes})
	if _, _, err := f.workspace.CommitCanvas(f.token, f.request.CanvasID, document.Revision, patch); err != nil {
		t.Fatal(err)
	}
}

func TestTeamWorkflowMixedTextGraphFrozenAndOrdered(t *testing.T) {
	f := mixedWorkflowFixture(t)
	run := f.start(t)
	if run.StepCount != 3 || run.StepIndex != 0 || run.Steps[0].NodeID != "first" {
		t.Fatalf("text input became a paid step or changed execution order: %+v", run)
	}
	var resources = map[string]string{}
	for index, nodeID := range []string{"first", "independent", "final"} {
		quote, err := f.workspace.QuoteTeamWorkflowRun(f.token, run.ID, f.generation)
		if err != nil {
			t.Fatal(err)
		}
		if index == 2 && (!reflect.DeepEqual(quote.ReferenceNodeIDs, []string{"slot-independent", "slot-first"}) || quote.Pricing.Points != 12) {
			t.Fatalf("final reference order or price changed: %+v", quote)
		}
		confirmation := TeamWorkflowConfirmation{CanvasRevision: quote.CanvasRevision, ConfigRevision: quote.ConfigRevision, RateRevision: quote.Pricing.RateRevision, Points: quote.Pricing.Points, StepOperationID: run.StepOperationID}
		run, err = f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, confirmation, f.generation)
		if err != nil {
			t.Fatal(err)
		}
		if index == 0 {
			var task model.Task
			if err := f.db.First(&task, "id = ?", run.TaskID).Error; err != nil {
				t.Fatal(err)
			}
			var input struct {
				Prompt string `json:"prompt"`
			}
			if err := json.Unmarshal([]byte(task.InputJSON), &input); err != nil || input.Prompt != "描绘 灯下的红伞" {
				t.Fatalf("text was not frozen into the first task: %+v %v", input, err)
			}
		}
		run, resources[nodeID] = deliverWorkflowChainStep(t, f, run)
		if index < 2 {
			run, err = f.workspace.PrepareNextTeamWorkflowStep(f.token, run.ID, confirmation.StepOperationID)
			if err != nil {
				t.Fatal(err)
			}
		}
	}
	if run.Status != "succeeded" || len(run.Outputs) != 1 || run.Outputs[0].ResourceID != resources["final"] || f.count(t, &model.TeamGenerationCharge{}) != 3 {
		t.Fatalf("mixed graph did not finish with three charges: %+v", run)
	}
	account, err := f.service.PointAccount(f.team.ID, f.owner)
	if err != nil || account.Account.Balance != 12 {
		t.Fatalf("unexpected graph balance: %+v %v", account.Account, err)
	}
}

func TestTeamWorkflowMixedTextChangeAndUnknownDoNotRepurchase(t *testing.T) {
	t.Run("changed before confirmation", func(t *testing.T) {
		f := mixedWorkflowFixture(t)
		run := f.start(t)
		quote := workflowChainConfirmation(t, f, run, "")
		mixedWorkflowSetText(t, f, "另一位成员修改了输入")
		if _, err := f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, quote, f.generation); !errors.Is(err, ErrGenerationChanged) {
			t.Fatalf("changed input admitted: %v", err)
		}
		if f.count(t, &model.TeamGenerationCharge{}) != 0 {
			t.Fatal("changed input created a charge")
		}
	})
	t.Run("unknown next step", func(t *testing.T) {
		f := mixedWorkflowFixture(t)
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
				t.Fatalf("unknown operation was not retained: %+v %v", view, err)
			}
		}
		if f.count(t, &model.TeamGenerationCharge{}) != 1 || f.count(t, &model.Task{}) != 1 {
			t.Fatal("unknown operation created another purchase")
		}
	})
	t.Run("change after admission keeps original receipt", func(t *testing.T) {
		f := mixedWorkflowFixture(t)
		run := f.start(t)
		confirmation := workflowChainConfirmation(t, f, run, "")
		run, err := f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, confirmation, f.generation)
		if err != nil {
			t.Fatal(err)
		}
		task, charge := run.TaskID, run.ChargeID
		mixedWorkflowSetText(t, f, "修改后的文本")
		replayed, err := f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, confirmation, f.generation)
		if err != nil || replayed.TaskID != task || replayed.ChargeID != charge {
			t.Fatalf("admitted operation could not be recovered: %+v %v", replayed, err)
		}
		run, _ = deliverWorkflowChainStep(t, f, run)
		if run.Status != "waiting_next" || run.TaskID != task {
			t.Fatalf("original delivery was lost: %+v", run)
		}
		if _, err := f.workspace.PrepareNextTeamWorkflowStep(f.token, run.ID, confirmation.StepOperationID); !errors.Is(err, ErrGenerationChanged) {
			t.Fatalf("changed input allowed a later purchase: %v", err)
		}
		if f.count(t, &model.TeamGenerationCharge{}) != 1 || f.count(t, &model.Task{}) != 1 {
			t.Fatal("changed input triggered another purchase")
		}
	})
	t.Run("concurrent confirmation", func(t *testing.T) {
		f := mixedWorkflowFixture(t)
		run := f.start(t)
		confirmation := workflowChainConfirmation(t, f, run, "")
		var group sync.WaitGroup
		for range 2 {
			group.Add(1)
			go func() {
				defer group.Done()
				_, _ = f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, confirmation, f.generation)
			}()
		}
		group.Wait()
		if f.count(t, &model.TeamGenerationCharge{}) != 1 || f.count(t, &model.Task{}) != 1 {
			t.Fatal("concurrent confirmation duplicated the purchase")
		}
	})
	t.Run("cancel before next step", func(t *testing.T) {
		f := mixedWorkflowFixture(t)
		run := f.start(t)
		confirmation := workflowChainConfirmation(t, f, run, "")
		run, err := f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, confirmation, f.generation)
		if err != nil {
			t.Fatal(err)
		}
		run, _ = deliverWorkflowChainStep(t, f, run)
		cancelled, err := f.workspace.CancelTeamWorkflowRun(context.Background(), f.token, run.ID, f.generation)
		if err != nil || cancelled.Status != "cancelled" || f.count(t, &model.TeamGenerationCharge{}) != 1 || f.count(t, &model.Task{}) != 1 {
			t.Fatalf("cancellation purchased a later step: %+v %v", cancelled, err)
		}
	})
}

func TestTeamWorkflowMixedTextGraphFakeUpstreamWorker(t *testing.T) {
	for _, target := range []string{"first", "final"} {
		t.Run(target, func(t *testing.T) { runWorkflowMixedFakeUpstreamWorker(t, target) })
	}
}

func runWorkflowMixedFakeUpstreamWorker(t *testing.T, target string) {
	t.Helper()
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
	picture := func(pixel color.RGBA) []byte {
		img := image.NewRGBA(image.Rect(0, 0, 2, 2))
		img.SetRGBA(0, 0, pixel)
		var out bytes.Buffer
		if err := png.Encode(&out, img); err != nil {
			t.Fatal(err)
		}
		return out.Bytes()
	}
	first, independent := picture(color.RGBA{R: 255, A: 255}), picture(color.RGBA{B: 255, A: 255})
	type request struct {
		prompt string
		images [][]byte
		err    error
	}
	requests := make(chan request, 4)
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		entry := request{}
		switch r.URL.Path {
		case "/v1/images/generations":
			var body map[string]any
			entry.err = json.NewDecoder(r.Body).Decode(&body)
			entry.prompt, _ = body["prompt"].(string)
		case "/v1/images/edits":
			entry.err = r.ParseMultipartForm(1 << 20)
			if entry.err == nil {
				entry.prompt = r.FormValue("prompt")
				for _, file := range r.MultipartForm.File["image"] {
					reader, err := file.Open()
					if err != nil {
						entry.err = err
						break
					}
					data, err := io.ReadAll(reader)
					_ = reader.Close()
					if err != nil {
						entry.err = err
						break
					}
					entry.images = append(entry.images, data)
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
		output := first
		if entry.prompt == "独立生成" {
			output = independent
		}
		w.Header().Set("Content-Type", "application/json")
		_ = json.NewEncoder(w).Encode(map[string]any{"data": []map[string]string{{"b64_json": base64.StdEncoding.EncodeToString(output)}}})
	}))
	t.Cleanup(upstream.Close)
	f := mixedWorkflowFixture(t, target)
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
	firstPrompt, finalPrompt := "描绘 灯下的红伞", "融合两张参考图"
	if target == "final" {
		firstPrompt, finalPrompt = "首张生成", "描绘 灯下的红伞"
	}
	for i, expected := range []struct {
		node, prompt string
		points       int64
	}{{"first", firstPrompt, 8}, {"independent", "独立生成", 8}, {"final", finalPrompt, 12}} {
		quote, err := f.workspace.QuoteTeamWorkflowRun(f.token, run.ID, f.generation)
		if err != nil || run.Steps[run.StepIndex].NodeID != expected.node || quote.Pricing.Points != expected.points {
			t.Fatalf("step %d quote: %+v %+v %v", i, run, quote, err)
		}
		confirmation := TeamWorkflowConfirmation{CanvasRevision: quote.CanvasRevision, ConfigRevision: quote.ConfigRevision, RateRevision: quote.Pricing.RateRevision, Points: quote.Pricing.Points, StepOperationID: run.StepOperationID}
		run, err = f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, confirmation, f.generation)
		if err != nil || run.TaskID == "" || run.ChargeID == "" {
			t.Fatalf("step %d admission: %+v %v", i, run, err)
		}
		taskID, chargeID := run.TaskID, run.ChargeID
		deadline := time.After(25 * time.Second)
		for {
			run, err = f.workspace.GetTeamWorkflowRun(f.token, run.ID, f.generation)
			if err != nil || run.Status == "failed" || run.Status == "cancelled" {
				t.Fatalf("step %d: %+v %v", i, run, err)
			}
			if run.Status == "waiting_next" || run.Status == "succeeded" {
				break
			}
			select {
			case <-time.After(100 * time.Millisecond):
			case <-deadline:
				t.Fatalf("step %d timed out: %+v", i, run)
			}
		}
		select {
		case observed := <-requests:
			if observed.err != nil || observed.prompt != expected.prompt {
				t.Fatalf("step %d upstream prompt: %+v", i, observed)
			}
			if i == 2 && (len(observed.images) != 2 || !bytes.Equal(observed.images[0], independent) || !bytes.Equal(observed.images[1], first)) {
				t.Fatalf("upstream reference bytes changed order: %d", len(observed.images))
			}
			if i < 2 && len(observed.images) != 0 {
				t.Fatalf("unexpected references: %d", len(observed.images))
			}
		default:
			t.Fatal("missing fake upstream request")
		}
		status, err := f.generation.Status(f.token, chargeID)
		if err != nil || status.Charge.TaskID != taskID || status.Charge.Status != "settled" {
			t.Fatalf("step %d settlement: %+v %v", i, status.Charge, err)
		}
		replay, err := f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, confirmation, f.generation)
		if err != nil || replay.Steps[i].TaskID != taskID {
			t.Fatalf("step %d replay: %+v %v", i, replay, err)
		}
		if i < 2 {
			run, err = f.workspace.PrepareNextTeamWorkflowStep(f.token, run.ID, confirmation.StepOperationID)
			if err != nil {
				t.Fatal(err)
			}
		}
	}
	account, err := f.service.PointAccount(f.team.ID, f.owner)
	if err != nil || run.Status != "succeeded" || f.count(t, &model.Task{}) != 3 || f.count(t, &model.TeamGenerationCharge{}) != 3 || account.Account.Balance != 12 {
		t.Fatalf("final run or balance: %+v %+v %v", run, account.Account, err)
	}
	select {
	case extra := <-requests:
		t.Fatalf("unexpected additional request: %+v", extra)
	default:
	}
}
