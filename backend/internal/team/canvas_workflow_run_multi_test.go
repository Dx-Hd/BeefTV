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
	"testing"
	"time"

	cw "infinite-canvas/backend/internal/canvasworkflow"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
)

func newWorkflowMultiReferenceFixture(t *testing.T) workflowRunFixture {
	t.Helper()
	f := newWorkflowGraphFixture(t)
	_, err := points.New(f.db).SaveImageRates(2, []points.ImageRate{{ModelKey: "fixture::image", Size: "1024x1024", Quality: "standard", PointsPerImage: 8, APICostMicros: 987654, AllowReferenceImage: true, ReferenceRates: []points.ImageReferenceRate{{ReferenceImages: 2, PointsPerImage: 12, APICostMicros: 1000000}}}}, "owner")
	if err != nil {
		t.Fatal(err)
	}
	definition := f.template.Definition
	for i := range definition.Edges {
		if definition.Edges[i].To == "third" {
			definition.Edges[i].Order = 1
		}
	}
	definition.Edges = append(definition.Edges, cw.Edge{From: "independent", To: "third", FromPort: "output", ToPort: "referenceImages", Order: 0})
	template, err := f.workspace.CreateWorkflow(f.token, cw.CreateRequest{Name: "多图参考", Definition: definition}, workflowRunCatalog{})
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
	doc, _ := json.Marshal(map[string]any{"id": "multi-canvas", "revision": 0, "title": "多图画布", "nodes": nodes, "connections": []any{
		map[string]any{"id": "first-second", "fromNodeId": "slot-first", "toNodeId": "slot-second"},
		map[string]any{"id": "first-third", "fromNodeId": "slot-first", "toNodeId": "slot-third"},
		map[string]any{"id": "independent-third", "fromNodeId": "slot-independent", "toNodeId": "slot-third"},
	}})
	canvas, err := f.workspace.CreateCanvas(f.token, doc)
	if err != nil {
		t.Fatal(err)
	}
	f.template = template
	f.request = TeamWorkflowStart{CanvasID: canvas.ID, InstanceID: "instance", CanvasRevision: canvas.Revision, TemplateRevision: template.Revision, ClientOperationID: "multi-intent"}
	return f
}

func prepareWorkflowMultiFinal(t *testing.T, f workflowRunFixture) (TeamWorkflowRun, map[string]string) {
	t.Helper()
	run := f.start(t)
	resources := map[string]string{}
	for _, item := range []struct{ node, reference string }{{"first", ""}, {"independent", ""}, {"second", "slot-first"}} {
		if run.Steps[run.StepIndex].NodeID != item.node {
			t.Fatalf("unexpected step: %+v", run)
		}
		confirmation := workflowChainConfirmation(t, f, run, item.reference)
		var err error
		run, err = f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, confirmation, f.generation)
		if err != nil {
			t.Fatal(err)
		}
		var resource string
		run, resource = deliverWorkflowChainStep(t, f, run)
		resources[item.node] = resource
		run, err = f.workspace.PrepareNextTeamWorkflowStep(f.token, run.ID, confirmation.StepOperationID)
		if err != nil {
			t.Fatal(err)
		}
	}
	return run, resources
}

func TestTeamWorkflowMultiReferenceQuoteAndReplay(t *testing.T) {
	f := newWorkflowMultiReferenceFixture(t)
	run, resources := prepareWorkflowMultiFinal(t, f)
	expectedNodes := []string{"slot-independent", "slot-first"}
	expectedResources := []string{resources["independent"], resources["first"]}
	if !reflect.DeepEqual(run.ReferenceNodeIDs, expectedNodes) || !reflect.DeepEqual(run.ReferenceResourceIDs, expectedResources) {
		t.Fatalf("reference receipt: %+v", run)
	}
	quote, err := f.workspace.QuoteTeamWorkflowRun(f.token, run.ID, f.generation)
	if err != nil || !reflect.DeepEqual(quote.ReferenceNodeIDs, expectedNodes) || quote.Pricing.ReferenceImages != 2 || quote.Pricing.Points != 12 {
		t.Fatalf("multi-reference quote: %+v %v", quote, err)
	}
	confirmation := TeamWorkflowConfirmation{CanvasRevision: quote.CanvasRevision, ConfigRevision: quote.ConfigRevision, RateRevision: quote.Pricing.RateRevision, Points: quote.Pricing.Points, StepOperationID: run.StepOperationID}
	run, err = f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, confirmation, f.generation)
	if err != nil || run.Status != "running" {
		t.Fatalf("confirmation: %+v %v", run, err)
	}
	var charge model.TeamGenerationCharge
	if err := f.db.Where("id = ?", run.ChargeID).First(&charge).Error; err != nil {
		t.Fatal(err)
	}
	if charge.ImageReferenceSnapshot != model.TeamImageReferenceSnapshot([]string{"resource:" + resources["independent"], "resource:" + resources["first"]}) {
		t.Fatal("charge did not preserve the confirmed reference order")
	}
	replay, err := f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, confirmation, f.generation)
	if err != nil || replay.TaskID != run.TaskID || f.count(t, &model.TeamGenerationCharge{}) != 4 {
		t.Fatalf("original-operation replay: %+v %v", replay, err)
	}
	run, _ = deliverWorkflowChainStep(t, f, run)
	if run.Status != "succeeded" || f.count(t, &model.Task{}) != 4 {
		t.Fatalf("multi-reference result: %+v", run)
	}
}

func TestTeamWorkflowMultiReferenceFakeUpstream(t *testing.T) {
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
	first := picture(color.RGBA{R: 255, A: 255})
	independent := picture(color.RGBA{B: 255, A: 255})
	type observed struct {
		prompt string
		images [][]byte
		err    error
	}
	requests := make(chan observed, 4)
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		entry := observed{}
		if r.URL.Path == "/v1/images/generations" {
			var body map[string]any
			entry.err = json.NewDecoder(r.Body).Decode(&body)
			entry.prompt, _ = body["prompt"].(string)
		} else if r.URL.Path == "/v1/images/edits" {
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
		} else {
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
	f := newWorkflowMultiReferenceFixture(t)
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
	for i := 0; i < 4; i++ {
		quote, err := f.workspace.QuoteTeamWorkflowRun(f.token, run.ID, f.generation)
		if err != nil {
			t.Fatal(err)
		}
		confirmation := TeamWorkflowConfirmation{CanvasRevision: quote.CanvasRevision, ConfigRevision: quote.ConfigRevision, RateRevision: quote.Pricing.RateRevision, Points: quote.Pricing.Points, StepOperationID: run.StepOperationID}
		run, err = f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, confirmation, f.generation)
		if err != nil {
			t.Fatal(err)
		}
		deadline := time.After(20 * time.Second)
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
			if observed.err != nil {
				t.Fatal(observed.err)
			}
			if i == 3 && (len(observed.images) != 2 || !bytes.Equal(observed.images[0], independent) || !bytes.Equal(observed.images[1], first)) {
				t.Fatalf("upstream received reference images in the wrong order: count=%d", len(observed.images))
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
	if run.Status != "succeeded" || f.count(t, &model.Task{}) != 4 || f.count(t, &model.TeamGenerationCharge{}) != 4 {
		t.Fatalf("multi-reference upstream result: %+v", run)
	}
	select {
	case extra := <-requests:
		t.Fatalf("unexpected additional request: %+v", extra)
	default:
	}
}

func TestTeamWorkflowMultiReferenceRejectsChangedSource(t *testing.T) {
	f := newWorkflowMultiReferenceFixture(t)
	run, resources := prepareWorkflowMultiFinal(t, f)
	if err := f.db.Model(&model.Resource{}).Where("id = ?", resources["first"]).Update("mime_type", "image/jpeg").Error; err != nil {
		t.Fatal(err)
	}
	if _, err := f.workspace.QuoteTeamWorkflowRun(f.token, run.ID, f.generation); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("changed second reference accepted: %v", err)
	}
	if f.count(t, &model.Task{}) != 3 || f.count(t, &model.TeamGenerationCharge{}) != 3 {
		t.Fatal("changed reference created a task or charge")
	}
}
