package team

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"net/http/httptest"
	"testing"
	"time"

	cw "infinite-canvas/backend/internal/canvasworkflow"
	"infinite-canvas/backend/internal/model"
)

func textWorkflowFixture(t *testing.T, text string, connections []any, prompts ...string) workflowRunFixture {
	t.Helper()
	f := newWorkflowRunFixture(t)
	templatePrompt := "模板中的旧提示词"
	if len(prompts) > 0 {
		templatePrompt = prompts[0]
	}
	definition := cw.Definition{Version: 1, Nodes: []cw.Node{
		{ID: "words", Title: "文本", Role: "input", MediaType: "text"},
		{ID: "picture", Title: "图片", Role: "operation", MediaType: "image", OperationID: "generate.image", OperationVersion: 1, Config: map[string]any{"modelOption": "fixture::image", "prompt": templatePrompt, "size": "1024x1024", "quality": "standard"}},
	}, Edges: []cw.Edge{{From: "words", To: "picture", FromPort: "output", ToPort: "prompt"}}, OutputNodeIDs: []string{"picture"}}
	template, err := f.workspace.CreateWorkflow(f.token, cw.CreateRequest{Name: "文本图片工作流", Definition: definition}, workflowRunCatalog{})
	if err != nil {
		t.Fatal(err)
	}
	if connections == nil {
		connections = []any{map[string]any{"id": "edge", "fromNodeId": "text-slot", "toNodeId": "image-slot"}}
	}
	document, err := json.Marshal(map[string]any{"id": "text-canvas", "revision": 0, "title": "合成画布", "nodes": []any{
		map[string]any{"id": "frame", "type": "reusable-workflow"},
		map[string]any{"id": "instance", "type": "workflow-control", "parentId": "frame", "metadata": map[string]any{"reusableWorkflow": map[string]any{"templateId": template.ID, "templateRevision": template.Revision, "definition": template.Definition}}},
		map[string]any{"id": "text-slot", "type": "text", "parentId": "frame", "metadata": map[string]any{"content": text, "workflowSlot": map[string]any{"instanceId": "instance", "nodeId": "words", "role": "input", "mediaType": "text"}}},
		map[string]any{"id": "image-slot", "type": "image", "parentId": "frame", "metadata": map[string]any{"workflowSlot": map[string]any{"instanceId": "instance", "nodeId": "picture", "role": "operation", "mediaType": "image"}}},
	}, "connections": connections})
	if err != nil {
		t.Fatal(err)
	}
	created, err := f.workspace.CreateCanvas(f.token, document)
	if err != nil {
		t.Fatal(err)
	}
	f.template = template
	f.request = TeamWorkflowStart{CanvasID: "text-canvas", InstanceID: "instance", CanvasRevision: created.Revision, TemplateRevision: template.Revision, ClientOperationID: "text-input-run"}
	return f
}

func TestTeamWorkflowTextInputIsFrozenAndReplayed(t *testing.T) {
	f := textWorkflowFixture(t, "灯下的雨", nil)
	run := f.start(t)
	if run.CanvasNodeID != "image-slot" || len(run.Steps) != 1 || run.Steps[0].NodeID != "picture" {
		t.Fatalf("text input was treated as a paid step: %+v", run)
	}
	if _, _, err := f.service.GrantPoints(f.team.ID, f.owner, "text-fund", 20, ""); err != nil {
		t.Fatal(err)
	}
	confirmation := f.quote(t, run)
	run, err := f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, confirmation, f.generation)
	if err != nil || run.TaskID == "" || run.ChargeID == "" {
		t.Fatalf("confirm failed: %+v %v", run, err)
	}
	var task model.Task
	if err := f.db.First(&task, "id = ?", run.TaskID).Error; err != nil {
		t.Fatal(err)
	}
	var input struct {
		Prompt string `json:"prompt"`
	}
	if err := json.Unmarshal([]byte(task.InputJSON), &input); err != nil || input.Prompt != "灯下的雨" {
		t.Fatalf("task did not freeze input text: %+v %v", input, err)
	}
	replayed, err := f.workspace.StartTeamWorkflowRun(f.token, f.template.ID, f.request)
	if err != nil || replayed.ID != run.ID || f.count(t, &model.TeamGenerationCharge{}) != 1 {
		t.Fatalf("replay changed operation: %+v %v", replayed, err)
	}
}

func TestTeamWorkflowTextInputRendersTemplateAndOrdinaryAt(t *testing.T) {
	for _, tc := range []struct{ name, template, text, want string }{
		{"empty template", "", "演员发邮件到 a@example.com", "演员发邮件到 a@example.com"},
		{"explicit placeholder", "请画@[node:words]，再次描绘@[node:words]", "红伞", "请画红伞，再次描绘红伞"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			f := textWorkflowFixture(t, tc.text, nil, tc.template)
			run := f.start(t)
			f.quote(t, run)
			raw, err := f.app.CanvasService().UserCanvasProject(f.team.ID, f.request.CanvasID)
			if err != nil {
				t.Fatal(err)
			}
			var doc struct {
				Nodes []map[string]any `json:"nodes"`
			}
			if err := json.Unmarshal(raw, &doc); err != nil {
				t.Fatal(err)
			}
			for _, node := range doc.Nodes {
				if node["id"] == "image-slot" {
					if got := node["metadata"].(map[string]any)["prompt"]; got != tc.want {
						t.Fatalf("got prompt %q, want %q", got, tc.want)
					}
					return
				}
			}
			t.Fatal("missing image slot")
		})
	}
}

func TestTeamWorkflowTextInputReachesFakeUpstream(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	requests := make(chan string, 2)
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodPost || r.URL.Path != "/v1/images/generations" {
			t.Errorf("unexpected fake upstream request: %s %s", r.Method, r.URL.Path)
			w.WriteHeader(http.StatusNotFound)
			return
		}
		var payload struct {
			Prompt string `json:"prompt"`
		}
		if err := json.NewDecoder(r.Body).Decode(&payload); err != nil {
			t.Error(err)
			w.WriteHeader(http.StatusBadRequest)
			return
		}
		requests <- payload.Prompt
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{"data":[{"b64_json":"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/a90AAAAASUVORK5CYII="}]}`))
	}))
	t.Cleanup(upstream.Close)
	f := textWorkflowFixture(t, "舞台上的红伞", nil)
	config, _ := json.Marshal(map[string]any{"imageModel": "fixture::image", "channels": []any{map[string]any{"id": "fixture", "enabled": true, "baseUrl": upstream.URL + "/v1", "apiKey": "fixture", "models": []string{"image"}, "modelProfiles": []any{map[string]any{"model": "image", "capability": "image", "protocol": "openai-image"}}}}})
	if err := f.app.SaveLocalModelConfig(config); err != nil {
		t.Fatal(err)
	}
	f.generation = NewGeneration(f.db, f.app, f.app.TaskService())
	if _, _, err := f.service.GrantPoints(f.team.ID, f.owner, "text-upstream-fund", 20, ""); err != nil {
		t.Fatal(err)
	}
	run := f.start(t)
	confirmation := f.quote(t, run)
	run, err := f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, confirmation, f.generation)
	if err != nil {
		t.Fatal(err)
	}
	f.app.StartWorker()
	t.Cleanup(func() {
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		_ = f.app.StopWorker(ctx)
	})
	select {
	case prompt := <-requests:
		if prompt != "舞台上的红伞" {
			t.Fatalf("upstream received different prompt: %q", prompt)
		}
	case <-time.After(15 * time.Second):
		t.Fatal("text input task did not reach the fake upstream")
	}
	replayed, err := f.workspace.StartTeamWorkflowRun(f.token, f.template.ID, f.request)
	if err != nil || replayed.ID != run.ID || f.count(t, &model.TeamGenerationCharge{}) != 1 {
		t.Fatalf("text workflow replay changed the paid operation: %+v %v", replayed, err)
	}
}

func TestTeamWorkflowStaticPromptAllowsOrdinaryAtAndRejectsReferences(t *testing.T) {
	for _, tc := range []struct {
		name, prompt string
		valid        bool
	}{
		{"email", "联系 editor@example.com", true},
		{"ordinary at sign", "画面中央写 @home", true},
		{"node reference", "参考 @[node:image]", false},
		{"media reference", "参考 @图片1", false},
		{"character reference", "参考 @角色 1", false},
		{"skill reference", "参考 @[skill:skill-id]", false},
	} {
		t.Run(tc.name, func(t *testing.T) {
			node := cw.Node{ID: "picture", Role: "operation", MediaType: "image", OperationID: "generate.image", OperationVersion: 1, Config: map[string]any{"modelOption": "fixture::image", "prompt": tc.prompt, "size": "1024x1024", "quality": "standard"}}
			if err := validateTeamWorkflowImageNode(node); (err == nil) != tc.valid {
				t.Fatalf("prompt acceptance for %q: %v", tc.prompt, err)
			}
		})
	}
}

func TestTeamWorkflowTextInputRejectsChangedCanvas(t *testing.T) {
	f := textWorkflowFixture(t, "原始提示词", nil)
	run := f.start(t)
	confirmation := f.quote(t, run)
	raw, err := f.app.CanvasService().UserCanvasProject(f.team.ID, f.request.CanvasID)
	if err != nil {
		t.Fatal(err)
	}
	var doc struct {
		Nodes []map[string]any `json:"nodes"`
	}
	if err := json.Unmarshal(raw, &doc); err != nil {
		t.Fatal(err)
	}
	for _, node := range doc.Nodes {
		if node["id"] == "text-slot" {
			node["metadata"].(map[string]any)["content"] = "另一位成员修改了输入"
		}
	}
	patch, _ := json.Marshal(map[string]any{"nodes": doc.Nodes})
	if _, _, err := f.app.CanvasService().CommitUserCanvasDocument(f.team.ID, f.request.CanvasID, run.CanvasRevision, patch); err != nil {
		t.Fatal(err)
	}
	if _, err := f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, confirmation, f.generation); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("changed input accepted: %v", err)
	}
	if f.count(t, &model.TeamGenerationCharge{}) != 0 {
		t.Fatal("changed input created a charge")
	}
}

func TestTeamWorkflowTextInputRejectsUnsafeOrMismatchedSlots(t *testing.T) {
	for _, tc := range []struct {
		name, text string
		edges      []any
	}{
		{"empty", "  ", nil},
		{"mention", "@[node:foreign]", nil},
		{"missing edge", "文字", []any{}},
		{"foreign edge", "文字", []any{map[string]any{"id": "edge", "fromNodeId": "instance", "toNodeId": "image-slot"}}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			f := textWorkflowFixture(t, tc.text, tc.edges)
			if _, err := f.workspace.StartTeamWorkflowRun(f.token, f.template.ID, f.request); err == nil {
				t.Fatal("unsafe or mismatched text input accepted")
			}
			if f.count(t, &model.TeamCanvasWorkflowRun{}) != 0 || f.count(t, &model.TeamGenerationCharge{}) != 0 {
				t.Fatal("invalid input created a run or charge")
			}
		})
	}
}
