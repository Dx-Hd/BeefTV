package team

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"reflect"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	cw "infinite-canvas/backend/internal/canvasworkflow"
	"infinite-canvas/backend/internal/database"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/repository"
	localtask "infinite-canvas/backend/internal/task"

	"gorm.io/gorm"
)

type workflowRunCatalog struct{}

func (workflowRunCatalog) ModelCatalog(_, _ string) (ModelCatalog, error) {
	return ModelCatalog{Models: []CatalogModel{{ModelKey: "fixture::image", DisplayName: "测试图片", Capability: "image"}}}, nil
}

func workflowRunMember(t *testing.T, service *Service, teamID string, owner Principal, login, role string) (model.TeamMember, string) {
	t.Helper()
	_, invite, err := service.Invite(teamID, owner, role, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	member, token, err := service.Join(invite, login, login, "fixture-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	return member, token
}

type workflowRunTasks struct {
	db          *gorm.DB
	outputs     []model.TaskOutput
	retrievable bool
	recoveries  int
}

func (f *workflowRunTasks) Get(teamID, taskID string) (*model.Task, error) {
	var task model.Task
	if err := f.db.Where("id = ? AND user_id = ?", taskID, teamID).First(&task).Error; err != nil {
		return nil, err
	}
	task.Outcome = &model.TaskOutcome{Phase: "running", Regenerate: "blocked"}
	if task.Status == model.TaskStatusSucceeded {
		task.Outcome.Phase = "ready"
		if f.retrievable {
			task.Outcome.Phase, task.Outcome.Reason = "retrievable", "delivery_pending"
		}
		task.Outputs = append([]model.TaskOutput(nil), f.outputs...)
	} else if task.Status == model.TaskStatusFailed {
		outcome, err := localtask.RetryOutcomeTx(repository.New(f.db), &task)
		if err != nil {
			return nil, err
		}
		task.Outcome = &outcome
	} else if task.Status == model.TaskStatusCancelled {
		task.Outcome.Phase = "cancelled"
	}
	return &task, nil
}

func (f *workflowRunTasks) Cancel(_ context.Context, teamID, taskID string) (*model.Task, error) {
	if err := f.db.Model(&model.Task{}).Where("id = ? AND user_id = ?", taskID, teamID).Update("status", model.TaskStatusCancelled).Error; err != nil {
		return nil, err
	}
	return f.Get(teamID, taskID)
}

func (f *workflowRunTasks) ResumeSucceededDelivery(_ context.Context, teamID, taskID string, _ int) (*model.Task, error) {
	f.retrievable = false
	f.recoveries++
	return f.Get(teamID, taskID)
}

type workflowRunFixture struct {
	service    *Service
	db         *gorm.DB
	workspace  *CanvasWorkspace
	app        *app.Service
	generation *Generation
	tasks      *workflowRunTasks
	team       model.Team
	owner      Principal
	member     model.TeamMember
	token      string
	viewer     string
	other      string
	template   cw.Template
	request    TeamWorkflowStart
}

func newWorkflowRunFixture(t *testing.T) workflowRunFixture {
	t.Helper()
	db, err := database.Open(database.Config{Driver: "sqlite", DSN: filepath.Join(t.TempDir(), "workflow-run.db")})
	if err != nil {
		t.Fatal(err)
	}
	if err := database.ConfigurePool(db); err != nil {
		t.Fatal(err)
	}
	connection, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = connection.Close() })
	if err := database.MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	if err := db.AutoMigrate(&model.TeamCanvasWorkflowRun{}); err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&model.Workspace{ID: "owner", Name: "owner"}).Error; err != nil {
		t.Fatal(err)
	}
	service := New(db)
	group, err := service.Create("owner", "测试团队")
	if err != nil {
		t.Fatal(err)
	}
	owner := Principal{WorkspaceID: "owner"}
	member, token := workflowRunMember(t, service, group.ID, owner, "run-editor", RoleEditor)
	_, viewer := workflowRunMember(t, service, group.ID, owner, "run-viewer", RoleViewer)
	_, other := workflowRunMember(t, service, group.ID, owner, "run-other", RoleEditor)
	appService := app.NewLocal(repository.New(db), t.TempDir())
	t.Cleanup(func() { _ = appService.Close() })
	if err := appService.SaveLocalModelConfig([]byte(`{"imageModel":"fixture::image","channels":[{"id":"fixture","enabled":true,"baseUrl":"https://example.invalid/v1","apiKey":"fixture-only","models":["image"],"modelProfiles":[{"model":"image","capability":"image","protocol":"openai-image"}]}]}`)); err != nil {
		t.Fatal(err)
	}
	workspace := NewCanvasWorkspace(db, appService.CanvasService(), appService.ResourceService(), appService)
	definition := cw.Definition{Version: 1, Nodes: []cw.Node{{ID: "picture", Title: "图片", Role: "operation", MediaType: "image", OperationID: "generate.image", OperationVersion: 1,
		Config: map[string]any{"modelOption": "fixture::image", "prompt": "合成测试场景", "size": "1024x1024", "quality": "standard"}}}, OutputNodeIDs: []string{"picture"}}
	template, err := workspace.CreateWorkflow(token, cw.CreateRequest{Name: "合成工作流", Definition: definition}, workflowRunCatalog{})
	if err != nil {
		t.Fatal(err)
	}
	document, err := json.Marshal(map[string]any{"id": "run-canvas", "revision": 0, "title": "合成画布", "nodes": []any{
		map[string]any{"id": "frame", "type": "reusable-workflow", "title": "工作流"},
		map[string]any{"id": "instance", "type": "workflow-control", "parentId": "frame", "metadata": map[string]any{"reusableWorkflow": map[string]any{"templateId": template.ID, "templateRevision": template.Revision, "definition": template.Definition}}},
		map[string]any{"id": "slot", "type": "image", "parentId": "frame", "metadata": map[string]any{"workflowSlot": map[string]any{"instanceId": "instance", "nodeId": "picture", "role": "operation", "mediaType": "image"}}},
	}, "connections": []any{}})
	if err != nil {
		t.Fatal(err)
	}
	created, err := workspace.CreateCanvas(token, document)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := points.New(db).SaveImageRates(0, []points.ImageRate{{ModelKey: "fixture::image", Size: "1024x1024", Quality: "standard", PointsPerImage: 8, APICostMicros: 987654}}, "owner"); err != nil {
		t.Fatal(err)
	}
	tasks := &workflowRunTasks{db: db}
	return workflowRunFixture{service: service, db: db, workspace: workspace, app: appService, generation: NewGeneration(db, appService, tasks), tasks: tasks,
		team: group, owner: owner, member: member, token: token, viewer: viewer, other: other, template: template,
		request: TeamWorkflowStart{CanvasID: "run-canvas", InstanceID: "instance", CanvasRevision: created.Revision, TemplateRevision: template.Revision, ClientOperationID: "fixture-run"}}
}

func (f workflowRunFixture) start(t *testing.T) TeamWorkflowRun {
	t.Helper()
	run, err := f.workspace.StartTeamWorkflowRun(f.token, f.template.ID, f.request)
	if err != nil {
		t.Fatal(err)
	}
	return run
}

func (f workflowRunFixture) quote(t *testing.T, run TeamWorkflowRun) TeamWorkflowConfirmation {
	t.Helper()
	quote, err := f.workspace.QuoteTeamWorkflowRun(f.token, run.ID, f.generation)
	if err != nil || quote.Pricing.Points != 8 || quote.CanvasRevision != run.CanvasRevision {
		t.Fatalf("quote: %+v %v", quote, err)
	}
	raw, _ := json.Marshal(quote)
	if strings.Contains(string(raw), "987654") || strings.Contains(string(raw), "apiCost") || strings.Contains(string(raw), "fixture-only") {
		t.Fatalf("quote disclosed private data: %s", raw)
	}
	return TeamWorkflowConfirmation{CanvasRevision: quote.CanvasRevision, ConfigRevision: quote.ConfigRevision, RateRevision: quote.Pricing.RateRevision, Points: quote.Pricing.Points}
}

func (f workflowRunFixture) count(t *testing.T, value any) int64 {
	t.Helper()
	var count int64
	if err := f.db.Model(value).Count(&count).Error; err != nil {
		t.Fatal(err)
	}
	return count
}

func TestTeamWorkflowRunSchemaContract(t *testing.T) {
	f := newWorkflowRunFixture(t)
	var columns []struct {
		Name string
		PK   int `gorm:"column:pk"`
	}
	if err := f.db.Raw("PRAGMA table_info('dxtv_team_canvas_workflow_runs')").Scan(&columns).Error; err != nil {
		t.Fatal(err)
	}
	want := []string{"id", "team_id", "member_id", "client_operation_id", "request_hash", "canvas_id", "instance_id", "template_id", "template_revision", "template_name", "source_canvas_revision", "canvas_revision", "node_id", "node_title", "canvas_node_id", "step_operation_id", "status", "confirmed_points", "config_revision", "rate_revision", "charge_id", "task_id", "resource_id", "error", "created_at", "updated_at"}
	actual := make([]string, 0, len(columns))
	for _, column := range columns {
		actual = append(actual, column.Name)
		if column.Name == "id" && column.PK != 1 {
			t.Fatal("run id is not the primary key")
		}
	}
	if !reflect.DeepEqual(actual, want) {
		t.Fatalf("run columns changed: %v", actual)
	}
	var indexes []struct {
		Name    string
		Unique  int
		Partial int
	}
	if err := f.db.Raw("PRAGMA index_list('dxtv_team_canvas_workflow_runs')").Scan(&indexes).Error; err != nil {
		t.Fatal(err)
	}
	contracts := map[string][]string{
		"idx_dxtv_team_workflow_run_intent": {"team_id", "member_id", "client_operation_id"},
		"idx_dxtv_team_workflow_run_step":   {"team_id", "step_operation_id"},
	}
	for name, expected := range contracts {
		found := false
		for _, index := range indexes {
			if index.Name == name && index.Unique == 1 && index.Partial == 0 {
				found = true
			}
		}
		if !found {
			t.Fatalf("missing full unique index %s", name)
		}
		var entries []struct{ Name string }
		if err := f.db.Raw("PRAGMA index_info('" + name + "')").Scan(&entries).Error; err != nil {
			t.Fatal(err)
		}
		var fields []string
		for _, entry := range entries {
			fields = append(fields, entry.Name)
		}
		if !reflect.DeepEqual(fields, expected) {
			t.Fatalf("index %s columns = %v", name, fields)
		}
	}
	row := model.TeamCanvasWorkflowRun{ID: "schema-one", TeamID: "team", MemberID: "member", ClientOperationID: "intent", RequestHash: "hash", CanvasID: "canvas", InstanceID: "instance", TemplateID: "template", TemplateRevision: 1, TemplateName: "fixture", SourceCanvasRevision: 1, CanvasRevision: 2, NodeID: "node", NodeTitle: "fixture", CanvasNodeID: "slot", StepOperationID: "step", Status: "waiting_confirmation"}
	if err := f.db.Create(&row).Error; err != nil {
		t.Fatal(err)
	}
	duplicate := row
	duplicate.ID, duplicate.StepOperationID = "schema-two", "different-step"
	if err := f.db.Create(&duplicate).Error; err == nil {
		t.Fatal("duplicate member intent was accepted")
	}
	duplicate = row
	duplicate.ID, duplicate.ClientOperationID = "schema-three", "different-intent"
	if err := f.db.Create(&duplicate).Error; err == nil {
		t.Fatal("duplicate team step operation was accepted")
	}
	duplicate = row
	duplicate.ID, duplicate.MemberID, duplicate.StepOperationID = "schema-four", "other-member", "different-step"
	if err := f.db.Create(&duplicate).Error; err != nil {
		t.Fatalf("different member intent was blocked: %v", err)
	}
}

func TestTeamWorkflowExecutionConfirmationAndOwnedDelivery(t *testing.T) {
	f := newWorkflowRunFixture(t)
	if _, err := f.workspace.StartTeamWorkflowRun(f.viewer, f.template.ID, f.request); !errors.Is(err, ErrForbidden) {
		t.Fatalf("viewer started: %v", err)
	}
	run := f.start(t)
	if run.TeamID != f.team.ID || run.MemberID != f.member.ID || run.TemplateRevision != f.template.Revision || run.SourceCanvasRevision != f.request.CanvasRevision || run.CanvasRevision <= f.request.CanvasRevision || run.Status != "waiting_confirmation" {
		t.Fatalf("unexpected run: %+v", run)
	}
	if f.count(t, &model.Task{}) != 0 || f.count(t, &model.TeamGenerationCharge{}) != 0 || f.count(t, &model.CanvasWorkflowRun{}) != 0 {
		t.Fatal("start created a paid task or personal workflow run")
	}
	replayed, err := f.workspace.StartTeamWorkflowRun(f.token, f.template.ID, f.request)
	if err != nil || replayed.ID != run.ID {
		t.Fatalf("start replay: %+v %v", replayed, err)
	}
	changed := f.request
	changed.CanvasRevision++
	if _, err := f.workspace.StartTeamWorkflowRun(f.token, f.template.ID, changed); !errors.Is(err, ErrPointOperationConflict) {
		t.Fatalf("changed start replay: %v", err)
	}
	duplicate := f.request
	duplicate.CanvasRevision, duplicate.ClientOperationID = run.CanvasRevision, "another-intent"
	if _, err := f.workspace.StartTeamWorkflowRun(f.token, f.template.ID, duplicate); err == nil {
		t.Fatal("a second run started on an active instance")
	}
	if _, err := f.workspace.QuoteTeamWorkflowRun(f.viewer, run.ID, f.generation); !errors.Is(err, ErrForbidden) {
		t.Fatalf("viewer quoted: %v", err)
	}
	if _, err := f.workspace.QuoteTeamWorkflowRun(f.other, run.ID, f.generation); !errors.Is(err, ErrForbidden) {
		t.Fatalf("other member quoted: %v", err)
	}
	confirmation := f.quote(t, run)
	wrong := confirmation
	wrong.Points++
	if _, err := f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, wrong, f.generation); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("wrong confirmed points: %v", err)
	}
	if f.count(t, &model.TeamGenerationCharge{}) != 0 {
		t.Fatal("mismatched points were charged")
	}
	if _, _, err := f.service.GrantPoints(f.team.ID, f.owner, "fund-run", 20, ""); err != nil {
		t.Fatal(err)
	}
	run, err = f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, confirmation, f.generation)
	if err != nil || run.Status != "running" || run.ChargeID == "" || run.TaskID == "" || run.Points != 8 {
		t.Fatalf("confirm: %+v %v", run, err)
	}
	if f.count(t, &model.Task{}) != 1 || f.count(t, &model.TeamGenerationCharge{}) != 1 || f.count(t, &model.CanvasWorkflowRun{}) != 0 {
		t.Fatal("team admission did not remain isolated")
	}
	again, err := f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, confirmation, f.generation)
	if err != nil || again.TaskID != run.TaskID || f.count(t, &model.Task{}) != 1 {
		t.Fatalf("confirmation replay created a new task: %+v %v", again, err)
	}
	if err := f.db.Create(&model.Resource{ID: "delivered", UserID: f.team.ID, Kind: "image", MimeType: "image/png", Status: model.ResourceStatusReady}).Error; err != nil {
		t.Fatal(err)
	}
	asset, _ := json.Marshal(map[string]any{"id": "asset-delivered", "kind": "image", "title": "合成结果", "coverUrl": "", "tags": []string{}, "data": map[string]any{"storageKey": "resource:delivered", "width": 1, "height": 1, "bytes": 1, "mimeType": "image/png"}})
	if _, err := f.workspace.CreateAsset(f.token, asset); err != nil {
		t.Fatal(err)
	}
	if err := f.db.Model(&model.Task{}).Where("id = ?", run.TaskID).Update("status", model.TaskStatusSucceeded).Error; err != nil {
		t.Fatal(err)
	}
	raw, err := f.workspace.Canvas(f.token, f.request.CanvasID)
	if err != nil {
		t.Fatal(err)
	}
	var doc map[string]any
	if err := json.Unmarshal(raw, &doc); err != nil {
		t.Fatal(err)
	}
	for _, item := range doc["nodes"].([]any) {
		node := item.(map[string]any)
		if node["id"] == "slot" {
			node["metadata"].(map[string]any)["storageKey"] = "resource:delivered"
			node["metadata"].(map[string]any)["assetId"] = "asset-delivered"
		}
	}
	patch, _ := json.Marshal(map[string]any{"nodes": doc["nodes"]})
	if _, _, err := f.workspace.CommitCanvas(f.token, f.request.CanvasID, int64(doc["revision"].(float64)), patch); err != nil {
		t.Fatal(err)
	}
	run, err = f.workspace.GetTeamWorkflowRun(f.token, run.ID, f.generation)
	if err != nil || run.Status != "running" || len(run.Outputs) != 0 {
		t.Fatalf("unverified output was accepted: %+v %v", run, err)
	}
	f.tasks.outputs = []model.TaskOutput{{OutputIndex: 0, MediaType: "image", ResourceID: "delivered", TargetBinding: &model.TaskOutputTarget{NodeID: "slot"}}}
	if err := f.db.Model(&model.Resource{}).Where("id = ?", "delivered").Update("user_id", "foreign-team").Error; err != nil {
		t.Fatal(err)
	}
	foreign, err := f.workspace.GetTeamWorkflowRun(f.token, run.ID, f.generation)
	if err != nil || foreign.Status != "running" || len(foreign.Outputs) != 0 {
		t.Fatalf("foreign result was accepted: %+v %v", foreign, err)
	}
	if err := f.db.Model(&model.Resource{}).Where("id = ?", "delivered").Update("user_id", f.team.ID).Error; err != nil {
		t.Fatal(err)
	}
	f.tasks.retrievable = true
	pending, err := f.workspace.GetTeamWorkflowRun(f.token, run.ID, f.generation)
	if err != nil || pending.Status != "running" || len(pending.Outputs) != 0 {
		t.Fatalf("pending delivery was marked complete: %+v %v", pending, err)
	}
	if _, err := f.workspace.RecoverTeamWorkflowDelivery(context.Background(), f.viewer, run.ID, f.generation); !errors.Is(err, ErrForbidden) {
		t.Fatalf("viewer recovered delivery: %v", err)
	}
	run, err = f.workspace.RecoverTeamWorkflowDelivery(context.Background(), f.token, run.ID, f.generation)
	if err != nil || run.Status != "succeeded" || len(run.Outputs) != 1 || run.Outputs[0].ResourceID != "delivered" || f.tasks.recoveries != 1 || f.count(t, &model.Task{}) != 1 {
		t.Fatalf("verified delivery recovery: %+v %v", run, err)
	}
	account, err := f.service.PointAccount(f.team.ID, f.owner)
	if err != nil || account.Account.Balance != 12 {
		t.Fatalf("unexpected balance: %+v %v", account.Account, err)
	}
}

func TestTeamWorkflowExecutionPreservesUnrelatedLargeIntegers(t *testing.T) {
	f := newWorkflowRunFixture(t)
	raw, err := f.workspace.Canvas(f.token, f.request.CanvasID)
	if err != nil {
		t.Fatal(err)
	}
	var document struct {
		Nodes []json.RawMessage `json:"nodes"`
	}
	if err := json.Unmarshal(raw, &document); err != nil {
		t.Fatal(err)
	}
	unrelated := json.RawMessage(`{"id":"unrelated","type":"text","metadata":{"large":9007199254740993,"negative":-9007199254740995,"nested":{"values":[12345678901234567890,9007199254740997]}}}`)
	document.Nodes = append(document.Nodes, unrelated)
	patch, err := json.Marshal(map[string]any{"nodes": document.Nodes})
	if err != nil {
		t.Fatal(err)
	}
	saved, _, err := f.workspace.CommitCanvas(f.token, f.request.CanvasID, f.request.CanvasRevision, patch)
	if err != nil {
		t.Fatal(err)
	}
	f.request.CanvasRevision = saved.Revision
	before, err := f.workspace.Canvas(f.token, f.request.CanvasID)
	if err != nil {
		t.Fatal(err)
	}
	f.start(t)
	after, err := f.workspace.Canvas(f.token, f.request.CanvasID)
	if err != nil {
		t.Fatal(err)
	}
	readNode := func(raw json.RawMessage) map[string]any {
		t.Helper()
		var doc struct {
			Nodes []json.RawMessage `json:"nodes"`
		}
		if err := json.Unmarshal(raw, &doc); err != nil {
			t.Fatal(err)
		}
		for _, item := range doc.Nodes {
			var node map[string]any
			decoder := json.NewDecoder(bytes.NewReader(item))
			decoder.UseNumber()
			if err := decoder.Decode(&node); err != nil {
				t.Fatal(err)
			}
			if node["id"] == "unrelated" {
				return node
			}
		}
		t.Fatal("unrelated node disappeared")
		return nil
	}
	beforeNode, afterNode := readNode(before), readNode(after)
	if !reflect.DeepEqual(beforeNode, afterNode) {
		t.Fatalf("unrelated node changed: before=%v after=%v", beforeNode, afterNode)
	}
	metadata := afterNode["metadata"].(map[string]any)
	if metadata["large"] != json.Number("9007199254740993") || metadata["negative"] != json.Number("-9007199254740995") {
		t.Fatalf("large integers changed: %v", metadata)
	}
	numbers := metadata["nested"].(map[string]any)["values"].([]any)
	if numbers[0] != json.Number("12345678901234567890") || numbers[1] != json.Number("9007199254740997") {
		t.Fatalf("nested large integers changed: %v", numbers)
	}
}

func TestTeamWorkflowExecutionDeliversFromFakeUpstream(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	var requests atomic.Int32
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodPost || r.URL.Path != "/v1/images/generations" {
			t.Errorf("unexpected fake upstream request: %s %s", r.Method, r.URL.Path)
			w.WriteHeader(http.StatusNotFound)
			return
		}
		var payload map[string]any
		if err := json.NewDecoder(r.Body).Decode(&payload); err != nil || payload["model"] != "image" || payload["prompt"] != "合成测试场景" || payload["size"] != "1024x1024" || payload["quality"] != "standard" || payload["n"] != float64(1) {
			t.Errorf("fake upstream received unexpected parameters: %v", err)
			w.WriteHeader(http.StatusBadRequest)
			return
		}
		requests.Add(1)
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{"data":[{"b64_json":"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/a90AAAAASUVORK5CYII="}]}`))
	}))
	t.Cleanup(upstream.Close)
	f := newWorkflowRunFixture(t)
	config, _ := json.Marshal(map[string]any{"imageModel": "fixture::image", "channels": []any{map[string]any{"id": "fixture", "enabled": true, "baseUrl": upstream.URL + "/v1", "apiKey": "fixture", "models": []string{"image"}, "modelProfiles": []any{map[string]any{"model": "image", "capability": "image", "protocol": "openai-image"}}}}})
	if err := f.app.SaveLocalModelConfig(config); err != nil {
		t.Fatal(err)
	}
	f.generation = NewGeneration(f.db, f.app, f.app.TaskService())
	if _, _, err := f.service.GrantPoints(f.team.ID, f.owner, "fund-run", 20, ""); err != nil {
		t.Fatal(err)
	}
	run := f.start(t)
	confirmation := f.quote(t, run)
	run, err := f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, confirmation, f.generation)
	if err != nil || run.Status != "running" {
		t.Fatalf("admission: %+v %v", run, err)
	}
	f.app.StartWorker()
	t.Cleanup(func() {
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		_ = f.app.StopWorker(ctx)
	})
	ticker := time.NewTicker(100 * time.Millisecond)
	defer ticker.Stop()
	deadline := time.After(15 * time.Second)
	for {
		run, err = f.workspace.GetTeamWorkflowRun(f.token, run.ID, f.generation)
		if err != nil {
			t.Fatalf("run status: %v", err)
		}
		if run.Status == "succeeded" {
			if len(run.Outputs) != 1 || run.Outputs[0].ResourceID == "" || requests.Load() != 1 {
				t.Fatalf("wrong delivered output or request count: %+v %d", run, requests.Load())
			}
			break
		}
		if run.Status == "failed" || run.Status == "cancelled" {
			t.Fatalf("fake generation did not finish: %+v", run)
		}
		select {
		case <-ticker.C:
		case <-deadline:
			t.Fatalf("fake generation delivery timed out: %+v, requests=%d", run, requests.Load())
		}
	}
	account, err := f.service.PointAccount(f.team.ID, f.owner)
	if err != nil || account.Account.Balance != 12 || f.count(t, &model.TeamGenerationCharge{}) != 1 || f.count(t, &model.CanvasWorkflowRun{}) != 0 {
		t.Fatalf("unexpected settlement or personal run: %+v %v", account.Account, err)
	}
}

func TestTeamWorkflowExecutionRejectsFundsQuotaAndStaleCanvas(t *testing.T) {
	for _, kind := range []string{"funds", "quota", "stale"} {
		t.Run(kind, func(t *testing.T) {
			f := newWorkflowRunFixture(t)
			run := f.start(t)
			confirmation := f.quote(t, run)
			if kind != "funds" {
				if _, _, err := f.service.GrantPoints(f.team.ID, f.owner, "fund-run", 20, ""); err != nil {
					t.Fatal(err)
				}
			}
			if kind == "quota" {
				limit := int64(7)
				if err := f.db.Create(&model.TeamMemberPointLimit{MemberID: f.member.ID, TeamID: f.team.ID, Limit: &limit, Revision: 1}).Error; err != nil {
					t.Fatal(err)
				}
			}
			if kind == "stale" {
				if _, _, err := f.workspace.CommitCanvas(f.token, f.request.CanvasID, run.CanvasRevision, json.RawMessage(`{"title":"并发编辑"}`)); err != nil {
					t.Fatal(err)
				}
			}
			_, err := f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, confirmation, f.generation)
			want := map[string]error{"funds": ErrGenerationFunds, "quota": ErrGenerationQuota, "stale": ErrGenerationChanged}[kind]
			if !errors.Is(err, want) {
				t.Fatalf("expected %v, got %v", want, err)
			}
			if f.count(t, &model.TeamGenerationCharge{}) != 0 || f.count(t, &model.Task{}) != 0 {
				t.Fatal("rejected confirmation created a charge or task")
			}
		})
	}
}

func TestTeamWorkflowExecutionRecoveryNeverPurchases(t *testing.T) {
	f := newWorkflowRunFixture(t)
	run := f.start(t)
	confirmed := f.quote(t, run)
	if _, _, err := f.service.GrantPoints(f.team.ID, f.owner, "fund-run", 20, ""); err != nil {
		t.Fatal(err)
	}
	if err := f.db.Model(&model.TeamCanvasWorkflowRun{}).Where("id = ?", run.ID).Updates(map[string]any{"status": "submitting", "confirmed_points": confirmed.Points, "config_revision": confirmed.ConfigRevision, "rate_revision": confirmed.RateRevision}).Error; err != nil {
		t.Fatal(err)
	}
	for i := 0; i < 2; i++ {
		checking, err := f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, confirmed, f.generation)
		if err != nil || checking.Status != "checking" || f.count(t, &model.Task{}) != 0 {
			t.Fatalf("missing receipt triggered admission: %+v %v", checking, err)
		}
	}
	var row model.TeamCanvasWorkflowRun
	if err := f.db.First(&row, "id = ?", run.ID).Error; err != nil {
		t.Fatal(err)
	}
	charge, _, err := f.generation.Submit(f.token, GenerationRequest{OperationID: row.StepOperationID, CanvasID: row.CanvasID, NodeID: row.CanvasNodeID, CanvasRevision: row.CanvasRevision, ConfigRevision: row.ConfigRevision, RateRevision: row.RateRevision})
	if err != nil {
		t.Fatal(err)
	}
	for i := 0; i < 2; i++ {
		recovered, err := f.workspace.GetTeamWorkflowRun(f.token, run.ID, f.generation)
		if err != nil || recovered.Status != "running" || recovered.ChargeID != charge.ID || recovered.TaskID != charge.TaskID || f.count(t, &model.TeamGenerationCharge{}) != 1 || f.count(t, &model.Task{}) != 1 {
			t.Fatalf("original receipt recovery: %+v %v", recovered, err)
		}
	}
	if err := f.db.Model(&model.TeamGenerationCharge{}).Where("id = ?", charge.ID).Update("points", 9).Error; err != nil {
		t.Fatal(err)
	}
	if _, err := f.workspace.GetTeamWorkflowRun(f.token, run.ID, f.generation); !errors.Is(err, ErrGenerationReview) {
		t.Fatalf("mismatched receipt was accepted: %v", err)
	}
	if f.count(t, &model.Task{}) != 1 {
		t.Fatal("receipt mismatch triggered another task")
	}
}

func TestTeamWorkflowExecutionConcurrentConfirmation(t *testing.T) {
	f := newWorkflowRunFixture(t)
	run := f.start(t)
	confirmation := f.quote(t, run)
	if _, _, err := f.service.GrantPoints(f.team.ID, f.owner, "fund-run", 20, ""); err != nil {
		t.Fatal(err)
	}
	type confirmationResult struct {
		run TeamWorkflowRun
		err error
	}
	results := make(chan confirmationResult, 2)
	var wg sync.WaitGroup
	for i := 0; i < 2; i++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			result, err := f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, confirmation, f.generation)
			results <- confirmationResult{result, err}
		}()
	}
	wg.Wait()
	close(results)
	for result := range results {
		if result.err != nil || result.run.Status != "running" {
			t.Fatalf("concurrent confirmation did not return the original task: %+v %v", result.run, result.err)
		}
	}
	if n := f.count(t, &model.TeamGenerationCharge{}); n != 1 {
		t.Fatalf("concurrent confirmation charged %d times", n)
	}
	if n := f.count(t, &model.Task{}); n != 1 {
		t.Fatalf("concurrent confirmation created %d tasks", n)
	}
}

func TestTeamWorkflowExecutionMemberAuthorizationMatrix(t *testing.T) {
	f := newWorkflowRunFixture(t)
	_, admin := workflowRunMember(t, f.service, f.team.ID, f.owner, "run-admin", RoleAdmin)
	run := f.start(t)
	confirmation := f.quote(t, run)
	for label, token := range map[string]string{"viewer": f.viewer, "other editor": f.other, "admin": admin} {
		if _, err := f.workspace.GetTeamWorkflowRun(token, run.ID, f.generation); err != nil {
			t.Fatalf("%s could not read run: %v", label, err)
		}
		if _, err := f.workspace.QuoteTeamWorkflowRun(token, run.ID, f.generation); !errors.Is(err, ErrForbidden) {
			t.Fatalf("%s quoted another member's run: %v", label, err)
		}
		if _, err := f.workspace.ConfirmTeamWorkflowRun(token, run.ID, confirmation, f.generation); !errors.Is(err, ErrForbidden) {
			t.Fatalf("%s confirmed another member's run: %v", label, err)
		}
	}
	if _, err := f.workspace.RecoverTeamWorkflowDelivery(context.Background(), f.other, run.ID, f.generation); !errors.Is(err, ErrForbidden) {
		t.Fatalf("other editor recovered run: %v", err)
	}
	if err := f.service.UpdateMember(f.team.ID, f.member.ID, f.owner, RoleViewer, nil); err != nil {
		t.Fatal(err)
	}
	if _, err := f.workspace.GetTeamWorkflowRun(f.token, run.ID, f.generation); err != nil {
		t.Fatalf("downgraded viewer could not read: %v", err)
	}
	if _, err := f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, confirmation, f.generation); !errors.Is(err, ErrForbidden) {
		t.Fatalf("downgraded viewer confirmed: %v", err)
	}
	if _, err := f.workspace.CancelTeamWorkflowRun(context.Background(), f.token, run.ID, f.generation); !errors.Is(err, ErrForbidden) {
		t.Fatalf("downgraded viewer cancelled: %v", err)
	}
	if _, err := f.workspace.RecoverTeamWorkflowDelivery(context.Background(), f.token, run.ID, f.generation); !errors.Is(err, ErrForbidden) {
		t.Fatalf("downgraded viewer recovered: %v", err)
	}
	cancelled, err := f.workspace.CancelTeamWorkflowRun(context.Background(), admin, run.ID, f.generation)
	if err != nil || cancelled.Status != "cancelled" || f.count(t, &model.TeamGenerationCharge{}) != 0 || f.count(t, &model.Task{}) != 0 {
		t.Fatalf("admin cancellation: %+v %v", cancelled, err)
	}
}

func TestTeamWorkflowExecutionFindAndRecoveryAfterRestart(t *testing.T) {
	f := newWorkflowRunFixture(t)
	_, admin := workflowRunMember(t, f.service, f.team.ID, f.owner, "recovery-admin", RoleAdmin)
	otherTeam, err := f.service.Create("owner", "其他团队")
	if err != nil {
		t.Fatal(err)
	}
	_, outsider := workflowRunMember(t, f.service, otherTeam.ID, f.owner, "recovery-outsider", RoleEditor)
	run := f.start(t)
	confirmation := f.quote(t, run)
	if _, _, err := f.service.GrantPoints(f.team.ID, f.owner, "recovery-fund", 20, ""); err != nil {
		t.Fatal(err)
	}
	if err := f.db.Model(&model.TeamCanvasWorkflowRun{}).Where("id = ?", run.ID).Updates(map[string]any{"status": "submitting", "confirmed_points": confirmation.Points, "config_revision": confirmation.ConfigRevision, "rate_revision": confirmation.RateRevision}).Error; err != nil {
		t.Fatal(err)
	}
	restarted := NewCanvasWorkspace(f.db, f.app.CanvasService(), f.app.ResourceService(), f.app)
	generation := NewGeneration(f.db, f.app, f.tasks)
	missing, err := restarted.FindTeamWorkflowRun(outsider, f.request.CanvasID, f.request.InstanceID, generation)
	if err != nil || missing != nil {
		t.Fatalf("other team found run: %+v %v", missing, err)
	}
	for _, token := range []string{f.token, f.viewer, admin} {
		found, err := restarted.FindTeamWorkflowRun(token, f.request.CanvasID, f.request.InstanceID, generation)
		if err != nil || found == nil || found.ID != run.ID || found.ClientOperationID != f.request.ClientOperationID || found.Status != "checking" {
			t.Fatalf("missing receipt lookup: %+v %v", found, err)
		}
	}
	for _, action := range []func() (TeamWorkflowRun, error){
		func() (TeamWorkflowRun, error) { return restarted.GetTeamWorkflowRun(f.token, run.ID, generation) },
		func() (TeamWorkflowRun, error) {
			return restarted.ConfirmTeamWorkflowRun(f.token, run.ID, confirmation, generation)
		},
		func() (TeamWorkflowRun, error) {
			return restarted.CancelTeamWorkflowRun(context.Background(), f.token, run.ID, generation)
		},
		func() (TeamWorkflowRun, error) {
			return restarted.RecoverTeamWorkflowDelivery(context.Background(), f.token, run.ID, generation)
		},
	} {
		view, err := action()
		if err != nil || view.Status != "checking" || f.count(t, &model.Task{}) != 0 || f.count(t, &model.TeamGenerationCharge{}) != 0 {
			t.Fatalf("missing receipt triggered a task: %+v %v", view, err)
		}
	}
	var row model.TeamCanvasWorkflowRun
	if err := f.db.First(&row, "id = ?", run.ID).Error; err != nil {
		t.Fatal(err)
	}
	charge, _, err := generation.Submit(f.token, GenerationRequest{OperationID: row.StepOperationID, CanvasID: row.CanvasID, NodeID: row.CanvasNodeID, CanvasRevision: row.CanvasRevision, ConfigRevision: row.ConfigRevision, RateRevision: row.RateRevision})
	if err != nil {
		t.Fatal(err)
	}
	found, err := restarted.FindTeamWorkflowRun(f.viewer, f.request.CanvasID, f.request.InstanceID, generation)
	if err != nil || found == nil || found.ChargeID != charge.ID || found.TaskID != charge.TaskID || found.Status != "running" {
		t.Fatalf("restart did not recover original receipt: %+v %v", found, err)
	}
	if _, err := restarted.RecoverTeamWorkflowDelivery(context.Background(), f.token, run.ID, generation); !errors.Is(err, ErrGenerationReview) || f.tasks.recoveries != 0 {
		t.Fatalf("running task was resumed as a delivery: %v", err)
	}
	cancelled, err := restarted.CancelTeamWorkflowRun(context.Background(), admin, run.ID, generation)
	if err != nil || cancelled.TaskID != charge.TaskID || cancelled.Status != "cancelled" || f.count(t, &model.Task{}) != 1 || f.count(t, &model.TeamGenerationCharge{}) != 1 {
		t.Fatalf("admin did not cancel original task: %+v %v", cancelled, err)
	}
}

func TestTeamWorkflowExecutionRolesCancellationAndTampering(t *testing.T) {
	t.Run("team isolation and revocation", func(t *testing.T) {
		f := newWorkflowRunFixture(t)
		run := f.start(t)
		confirmation := f.quote(t, run)
		otherTeam, err := f.service.Create("owner", "其他团队")
		if err != nil {
			t.Fatal(err)
		}
		_, outsider := workflowRunMember(t, f.service, otherTeam.ID, f.owner, "outsider", RoleEditor)
		if _, err := f.workspace.GetTeamWorkflowRun(outsider, run.ID, f.generation); !errors.Is(err, gorm.ErrRecordNotFound) {
			t.Fatalf("other team accessed run: %v", err)
		}
		if _, err := f.workspace.ConfirmTeamWorkflowRun(f.viewer, run.ID, confirmation, f.generation); !errors.Is(err, ErrForbidden) {
			t.Fatalf("viewer confirmed: %v", err)
		}
		active := false
		if err := f.service.UpdateMember(f.team.ID, f.member.ID, f.owner, RoleEditor, &active); err != nil {
			t.Fatal(err)
		}
		if _, err := f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, confirmation, f.generation); !errors.Is(err, ErrCredentials) {
			t.Fatalf("revoked member confirmed: %v", err)
		}
		if f.count(t, &model.TeamGenerationCharge{}) != 0 {
			t.Fatal("revoked member created a charge")
		}
	})
	t.Run("cancel before confirmation", func(t *testing.T) {
		f := newWorkflowRunFixture(t)
		run := f.start(t)
		confirmation := f.quote(t, run)
		if _, err := f.workspace.CancelTeamWorkflowRun(context.Background(), f.other, run.ID, f.generation); !errors.Is(err, ErrForbidden) {
			t.Fatalf("other editor cancelled: %v", err)
		}
		cancelled, err := f.workspace.CancelTeamWorkflowRun(context.Background(), f.token, run.ID, f.generation)
		if err != nil || cancelled.Status != "cancelled" {
			t.Fatalf("cancel: %+v %v", cancelled, err)
		}
		replayed, err := f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, confirmation, f.generation)
		if err != nil || replayed.Status != "cancelled" || f.count(t, &model.Task{}) != 0 {
			t.Fatalf("cancelled run was submitted: %+v %v", replayed, err)
		}
	})
	t.Run("cancel admitted task", func(t *testing.T) {
		f := newWorkflowRunFixture(t)
		if _, _, err := f.service.GrantPoints(f.team.ID, f.owner, "fund-run", 20, ""); err != nil {
			t.Fatal(err)
		}
		run := f.start(t)
		confirmation := f.quote(t, run)
		run, err := f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, confirmation, f.generation)
		if err != nil {
			t.Fatal(err)
		}
		cancelled, err := f.workspace.CancelTeamWorkflowRun(context.Background(), f.token, run.ID, f.generation)
		if err != nil || cancelled.Status != "cancelled" || cancelled.TaskID != run.TaskID {
			t.Fatalf("cancel original task: %+v %v", cancelled, err)
		}
		account, err := f.service.PointAccount(f.team.ID, f.owner)
		if err != nil || account.Account.Balance != 20 || f.count(t, &model.Task{}) != 1 {
			t.Fatalf("cancel accounting: %+v %v", account.Account, err)
		}
	})
	t.Run("malformed parent values", func(t *testing.T) {
		f := newWorkflowRunFixture(t)
		var canvas model.CanvasProject
		if err := f.db.First(&canvas, "id = ?", f.request.CanvasID).Error; err != nil {
			t.Fatal(err)
		}
		var doc map[string]any
		if err := json.Unmarshal([]byte(canvas.PayloadJSON), &doc); err != nil {
			t.Fatal(err)
		}
		for _, item := range doc["nodes"].([]any) {
			node := item.(map[string]any)
			if node["id"] == "instance" || node["id"] == "slot" {
				node["parentId"] = map[string]any{"forged": true}
			}
		}
		raw, _ := json.Marshal(doc)
		if err := f.db.Model(&canvas).Update("payload_json", string(raw)).Error; err != nil {
			t.Fatal(err)
		}
		if _, err := f.workspace.StartTeamWorkflowRun(f.token, f.template.ID, f.request); err == nil {
			t.Fatal("malformed instance was accepted")
		}
		if f.count(t, &model.TeamCanvasWorkflowRun{}) != 0 || f.count(t, &model.Task{}) != 0 {
			t.Fatal("malformed instance created a run or task")
		}
	})
}

func TestTeamWorkflowExecutionRejectsTamperedCanvas(t *testing.T) {
	cases := map[string]func(map[string]any){
		"changed template": func(doc map[string]any) {
			control := doc["nodes"].([]any)[1].(map[string]any)
			state := control["metadata"].(map[string]any)["reusableWorkflow"].(map[string]any)
			definition := state["definition"].(map[string]any)
			node := definition["nodes"].([]any)[0].(map[string]any)
			node["config"].(map[string]any)["prompt"] = "forged"
		},
		"unexpected reference": func(doc map[string]any) {
			doc["connections"] = []any{map[string]any{"id": "edge", "fromNodeId": "foreign", "toNodeId": "slot"}}
		},
		"occupied slot": func(doc map[string]any) {
			slot := doc["nodes"].([]any)[2].(map[string]any)
			slot["metadata"].(map[string]any)["taskId"] = "existing-task"
		},
		"duplicate slot": func(doc map[string]any) {
			nodes := doc["nodes"].([]any)
			doc["nodes"] = append(nodes, nodes[2])
		},
	}
	for name, mutate := range cases {
		t.Run(name, func(t *testing.T) {
			f := newWorkflowRunFixture(t)
			var canvas model.CanvasProject
			if err := f.db.First(&canvas, "id = ?", f.request.CanvasID).Error; err != nil {
				t.Fatal(err)
			}
			var doc map[string]any
			if err := json.Unmarshal([]byte(canvas.PayloadJSON), &doc); err != nil {
				t.Fatal(err)
			}
			mutate(doc)
			raw, _ := json.Marshal(doc)
			if err := f.db.Model(&canvas).Update("payload_json", string(raw)).Error; err != nil {
				t.Fatal(err)
			}
			if _, err := f.workspace.StartTeamWorkflowRun(f.token, f.template.ID, f.request); err == nil {
				t.Fatal("tampered canvas was accepted")
			}
			if f.count(t, &model.TeamCanvasWorkflowRun{}) != 0 || f.count(t, &model.Task{}) != 0 || f.count(t, &model.TeamGenerationCharge{}) != 0 {
				t.Fatal("tampered canvas created a run, task, or charge")
			}
		})
	}
}

func TestTeamWorkflowExecutionRejectsUnsupportedDefinitions(t *testing.T) {
	for index, mutate := range []func(*cw.Definition){
		func(d *cw.Definition) { d.Nodes[0].Config["seed"] = float64(42) },
		func(d *cw.Definition) { d.Nodes[0].Config["prompt"] = "@[node:foreign]" },
		func(d *cw.Definition) { delete(d.Nodes[0].Config, "quality") },
		func(d *cw.Definition) {
			d.Nodes[0].OperationID = "video.depth"
			d.Nodes[0].MediaType = "video"
			d.Nodes[0].Config = nil
		},
	} {
		t.Run(fmt.Sprintf("case-%d", index), func(t *testing.T) {
			definition := cw.Definition{Version: 1, Nodes: []cw.Node{{ID: "image", Title: "图片", Role: "operation", MediaType: "image", OperationID: "generate.image", OperationVersion: 1,
				Config: map[string]any{"modelOption": "fixture::image", "prompt": "fixture", "size": "1024x1024", "quality": "standard"}}}, OutputNodeIDs: []string{"image"}}
			mutate(&definition)
			if _, err := teamWorkflowImage(definition); err == nil {
				t.Fatal("unsupported definition was accepted")
			}
		})
	}
}
