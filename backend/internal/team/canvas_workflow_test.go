package team

import (
	"encoding/json"
	"errors"
	"strings"
	"sync"
	"testing"
	"time"

	"infinite-canvas/backend/internal/canvas"
	cw "infinite-canvas/backend/internal/canvasworkflow"
	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/modelcatalog"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/pricing"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

type syntheticWorkflowCatalog struct{}

func (syntheticWorkflowCatalog) ModelCatalog(_ string, _ string) (ModelCatalog, error) {
	return ModelCatalog{Models: []CatalogModel{{ModelKey: "fixture::image", DisplayName: "测试图片", Capability: "image"}, {ModelKey: "fixture::video", DisplayName: "测试视频", Capability: "video"}}}, nil
}

func syntheticWorkflow(resource string) cw.Definition {
	return cw.Definition{
		Version: 1, PresentationVersion: 1,
		Nodes: []cw.Node{
			{ID: "input", Title: "输入图片", Role: "input", MediaType: "image", ResourceID: resource, UseDefault: true},
			{ID: "generate", Title: "生成图片", Role: "operation", MediaType: "image", OperationID: "generate.image", OperationVersion: 1, Config: map[string]any{"modelOption": "fixture::image", "prompt": "合成测试提示", "size": "1024x1024"}},
		},
		Edges:         []cw.Edge{{From: "input", To: "generate", FromPort: "output", ToPort: "referenceImages"}},
		OutputNodeIDs: []string{"generate"},
	}
}

func workflowMember(t *testing.T, service *Service, teamID string, owner Principal, login, role string) (model.TeamMember, string) {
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

func TestTeamWorkflowCRUDIsolationAndSafeProjection(t *testing.T) {
	service, db, first, owner := fixture(t)
	second, err := service.Create("owner", "其他团队")
	if err != nil {
		t.Fatal(err)
	}
	editorMember, editor := workflowMember(t, service, first.ID, owner, "editor", RoleEditor)
	_, viewer := workflowMember(t, service, first.ID, owner, "viewer", RoleViewer)
	_, outsider := workflowMember(t, service, second.ID, owner, "outsider", RoleEditor)
	resources := []model.Resource{
		{ID: "team-image", UserID: first.ID, Kind: "image", MimeType: "image/png", Status: model.ResourceStatusReady, Endpoint: "fixture-private-address", PublicURL: "fixture-private-url"},
		{ID: "team-image-2", UserID: first.ID, Kind: "image", MimeType: "image/png", Status: model.ResourceStatusReady},
		{ID: "foreign-image", UserID: second.ID, Kind: "image", MimeType: "image/png", Status: model.ResourceStatusReady},
	}
	if err := db.Create(&resources).Error; err != nil {
		t.Fatal(err)
	}
	workspace := NewCanvasWorkspace(db, canvas.New(repository.New(db), nil), nil, nil)
	catalog := syntheticWorkflowCatalog{}
	created, err := workspace.CreateWorkflow(editor, cw.CreateRequest{Name: "测试流程", Description: "测试", Definition: syntheticWorkflow("team-image")}, catalog)
	if err != nil || created.Revision != 1 || created.ID == "" {
		t.Fatalf("create: %+v %v", created, err)
	}
	if created.Definition.Nodes[1].Config["modelOption"] != "fixture::image" || created.Definition.Nodes[1].Config["prompt"] != "合成测试提示" {
		t.Fatalf("public definition lost settings: %+v", created.Definition)
	}
	visible, err := workspace.Workflows(viewer)
	if err != nil || len(visible) != 1 || visible[0].ID != created.ID {
		t.Fatalf("viewer list: %+v %v", visible, err)
	}
	if other, err := workspace.Workflows(outsider); err != nil || len(other) != 0 {
		t.Fatalf("other team list: %+v %v", other, err)
	}
	if _, err := workspace.Workflow(outsider, created.ID, 0); !errors.Is(err, gorm.ErrRecordNotFound) {
		t.Fatalf("cross-team detail: %v", err)
	}
	if _, err := workspace.CreateWorkflow(viewer, cw.CreateRequest{Name: "no", Definition: syntheticWorkflow("team-image")}, catalog); !errors.Is(err, ErrForbidden) {
		t.Fatalf("viewer created workflow: %v", err)
	}
	if err := workspace.DeleteWorkflow(viewer, created.ID); !errors.Is(err, ErrForbidden) {
		t.Fatalf("viewer deleted workflow: %v", err)
	}
	updated, err := workspace.UpdateWorkflow(editor, created.ID, cw.UpdateRequest{Name: "新版本", Definition: syntheticWorkflow("team-image-2"), ExpectedRevision: 1}, catalog)
	if err != nil || updated.Revision != 2 {
		t.Fatalf("update: %+v %v", updated, err)
	}
	old, err := workspace.Workflow(viewer, created.ID, 1)
	if err != nil || old.Name != "测试流程" || old.Definition.Nodes[0].ResourceID != "team-image" {
		t.Fatalf("old revision: %+v %v", old, err)
	}
	if _, err := workspace.UpdateWorkflow(editor, created.ID, cw.UpdateRequest{Name: "冲突", Definition: syntheticWorkflow("team-image"), ExpectedRevision: 1}, catalog); err == nil {
		t.Fatal("stale revision was accepted")
	}
	for _, id := range []string{"team-image", "team-image-2"} {
		if err := repository.New(db).DeleteResource(first.ID, id); err == nil {
			t.Fatalf("referenced resource %s was deleted", id)
		}
	}
	body, _ := json.Marshal(struct {
		Workflow   cw.Template    `json:"workflow"`
		Operations []cw.Operation `json:"operations"`
	}{Workflow: updated})
	for _, private := range []string{"fixture-private-address", "fixture-private-url", "apiCost", "apiKey", "baseUrl", "RecipeCipher"} {
		if strings.Contains(string(body), private) {
			t.Fatalf("private field leaked: %s", private)
		}
	}
	var personalRuns, tasks int64
	if err := db.Model(&model.CanvasWorkflowRun{}).Count(&personalRuns).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Model(&model.Task{}).Count(&tasks).Error; err != nil {
		t.Fatal(err)
	}
	if personalRuns != 0 || tasks != 0 {
		t.Fatalf("template management created runs or tasks: %d/%d", personalRuns, tasks)
	}
	if err := service.UpdateMember(first.ID, editorMember.ID, owner, RoleEditor, teamBool(false)); err != nil {
		t.Fatal(err)
	}
	if _, err := workspace.Workflow(editor, created.ID, 0); !errors.Is(err, ErrCredentials) {
		t.Fatalf("disabled member access: %v", err)
	}
	_, newEditor := workflowMember(t, service, first.ID, owner, "new-editor", RoleEditor)
	if err := workspace.DeleteWorkflow(newEditor, created.ID); err != nil {
		t.Fatal(err)
	}
	if err := repository.New(db).DeleteResource(first.ID, "team-image"); err != nil {
		t.Fatalf("deleted template kept its resource reference: %v", err)
	}
}

func TestTeamWorkflowRejectsPrivateRecipesAndForeignReferences(t *testing.T) {
	service, db, group, owner := fixture(t)
	_, token := workflowMember(t, service, group.ID, owner, "editor", RoleEditor)
	other, err := service.Create("owner", "其他团队")
	if err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&model.Resource{ID: "foreign", UserID: other.ID, Kind: "image", MimeType: "image/png", Status: model.ResourceStatusReady}).Error; err != nil {
		t.Fatal(err)
	}
	workspace := NewCanvasWorkspace(db, canvas.New(repository.New(db), nil), nil, nil)
	catalog := syntheticWorkflowCatalog{}
	cases := map[string]func(*cw.Definition){
		"foreign resource":  func(d *cw.Definition) { d.Nodes[0].ResourceID = "foreign" },
		"source task":       func(d *cw.Definition) { d.Nodes[1].SourceTaskID = "personal-task" },
		"private endpoint":  func(d *cw.Definition) { d.Nodes[1].Config["baseUrl"] = "fixture-private-address" },
		"private key":       func(d *cw.Definition) { d.Nodes[1].Config["apiKey"] = "fixture-private-key" },
		"unavailable model": func(d *cw.Definition) { d.Nodes[1].Config["modelOption"] = "personal::model" },
		"malformed model":   func(d *cw.Definition) { d.Nodes[1].Config["modelOption"] = []any{"fixture::image"} },
		"unknown operation": func(d *cw.Definition) { d.Nodes[1].OperationID = "image.describe" },
		"input forged generation": func(d *cw.Definition) {
			d.Nodes[0].OperationID = "generate.image"
			d.Nodes[0].OperationVersion = 1
		},
		"constant forged generation": func(d *cw.Definition) {
			d.Nodes[0].Role = "constant"
			d.Nodes[0].OperationID = "generate.image"
		},
		"input forged version":  func(d *cw.Definition) { d.Nodes[0].OperationVersion = 1 },
		"input forged duration": func(d *cw.Definition) { d.Nodes[0].VideoDurationSourceNodeID = "input" },
		"legacy mismatched operation": func(d *cw.Definition) {
			d.Nodes[1].Role = "generation"
			d.Nodes[1].OperationID = "image.describe"
		},
		"legacy bad operation version": func(d *cw.Definition) {
			d.Nodes[1].Role = "generation"
			d.Nodes[1].OperationID = ""
			d.Nodes[1].OperationVersion = 2
		},
		"legacy unpriced model": func(d *cw.Definition) {
			d.Nodes[1].Role = "generation"
			d.Nodes[1].OperationID = ""
			d.Nodes[1].Config["modelOption"] = "personal::model"
		},
		"legacy text generation": func(d *cw.Definition) {
			d.Nodes[1].Role = "generation"
			d.Nodes[1].MediaType = "text"
			d.Nodes[1].OperationID = ""
		},
		"legacy depth wrong type": func(d *cw.Definition) {
			d.Nodes[1].Role = "depth"
			d.Nodes[1].OperationID = ""
			d.Nodes[1].Config = nil
		},
		"legacy depth mismatched operation": func(d *cw.Definition) {
			d.Nodes[1].Role = "depth"
			d.Nodes[1].OperationID = "image.describe"
		},
		"cycle": func(d *cw.Definition) {
			d.Edges = append(d.Edges, cw.Edge{From: "generate", To: "generate", FromPort: "output", ToPort: "referenceImages"})
		},
		"missing source": func(d *cw.Definition) { d.Edges[0].From = "missing" },
	}
	for name, mutate := range cases {
		t.Run(name, func(t *testing.T) {
			definition := syntheticWorkflow("")
			definition.Nodes[0].UseDefault = false
			mutate(&definition)
			if _, err := workspace.CreateWorkflow(token, cw.CreateRequest{Name: "invalid", Definition: definition}, catalog); err == nil {
				t.Fatal("unsafe definition was accepted")
			}
		})
	}
	var count int64
	if err := db.Model(&model.TeamCanvasWorkflow{}).Count(&count).Error; err != nil || count != 0 {
		t.Fatalf("invalid templates persisted: %d %v", count, err)
	}
}

func TestTeamWorkflowLegacyRolesNormalizeIntoValidatedOperations(t *testing.T) {
	service, db, group, owner := fixture(t)
	_, token := workflowMember(t, service, group.ID, owner, "editor", RoleEditor)
	workspace := NewCanvasWorkspace(db, canvas.New(repository.New(db), nil), nil, nil)
	generation := syntheticWorkflow("")
	generation.Nodes[0].UseDefault = false
	generation.Nodes[1].Role = "generation"
	generation.Nodes[1].OperationID = ""
	generation.Nodes[1].OperationVersion = 0
	created, err := workspace.CreateWorkflow(token, cw.CreateRequest{Name: "旧生成", Definition: generation}, syntheticWorkflowCatalog{})
	if err != nil || created.Definition.Nodes[1].Role != "operation" || created.Definition.Nodes[1].OperationID != "generate.image" {
		t.Fatalf("legacy generation: %+v %v", created, err)
	}
	depth := cw.Definition{
		Version: 1,
		Nodes: []cw.Node{
			{ID: "source", Title: "视频", Role: "input", MediaType: "video"},
			{ID: "depth", Title: "深度", Role: "depth", MediaType: "video"},
		},
		Edges: []cw.Edge{{From: "source", To: "depth"}}, OutputNodeIDs: []string{"depth"},
	}
	created, err = workspace.CreateWorkflow(token, cw.CreateRequest{Name: "旧深度", Definition: depth}, syntheticWorkflowCatalog{})
	if err != nil || created.Definition.Nodes[1].Role != "operation" || created.Definition.Nodes[1].OperationID != "video.depth" || created.Definition.Edges[0].ToPort != "video" {
		t.Fatalf("legacy depth: %+v %v", created, err)
	}
}

func TestTeamWorkflowCatalogUsesPublicProjection(t *testing.T) {
	service, db, group, owner := fixture(t)
	_, token := workflowMember(t, service, group.ID, owner, "editor", RoleEditor)
	if _, err := points.New(db).SaveImageRates(0, []points.ImageRate{{ModelKey: "fixture::image", Size: "1024x1024", Quality: "standard", PointsPerImage: 8, APICostMicros: 987654}}, "owner"); err != nil {
		t.Fatal(err)
	}
	catalog := modelcatalog.NewCatalogResponse(modelcatalog.CatalogSourceSystem, nil, []modelcatalog.PublicChannelCatalog{{ID: "fixture", Models: []modelcatalog.PublicChannelModel{{
		ModelKey: "image", DisplayName: "测试模型", Capability: "image", Protocol: model.ChannelInterfaceOpenAIImage, Available: true,
		CapabilityConfig: map[string]any{"version": 1, "apiKey": "fixture-secret", "baseUrl": "fixture-private-address", "image": map[string]any{"maxOutputs": 1, "apiKey": "fixture-nested-secret"}},
		Pricing:          &pricing.Table{}, VideoPricing: map[string]any{"currency": "fixture-private-cost"},
	}}}})
	domain := &catalogFixtureDomain{catalog: &catalog}
	generation := NewGeneration(db, catalogFixtureBinder{domain: domain}, nil)
	workspace := NewCanvasWorkspace(db, canvas.New(repository.New(db), nil), nil, nil)
	operations, err := workspace.WorkflowOperations(token, generation)
	if err != nil {
		t.Fatal(err)
	}
	raw, err := json.Marshal(operations)
	if err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(string(raw), "fixture::image") {
		t.Fatal("priced team model was omitted")
	}
	for _, private := range []string{"fixture-secret", "fixture-nested-secret", "fixture-private-address", "fixture-private-cost", "987654", "apiCost", "apiKey", "baseUrl"} {
		if strings.Contains(string(raw), private) {
			t.Fatalf("workflow catalog disclosed %s", private)
		}
	}
	definition := syntheticWorkflow("")
	definition.Nodes[0].UseDefault = false
	if _, err := workspace.CreateWorkflow(token, cw.CreateRequest{Name: "模板", Definition: definition}, generation); err != nil {
		t.Fatalf("create from public catalog: %v", err)
	}
}

func TestTeamWorkflowConcurrentRevisionConflict(t *testing.T) {
	service, db, group, owner := fixture(t)
	_, token := workflowMember(t, service, group.ID, owner, "editor", RoleEditor)
	workspace := NewCanvasWorkspace(db, canvas.New(repository.New(db), nil), nil, nil)
	definition := syntheticWorkflow("")
	definition.Nodes[0].UseDefault = false
	created, err := workspace.CreateWorkflow(token, cw.CreateRequest{Name: "初始", Definition: definition}, syntheticWorkflowCatalog{})
	if err != nil {
		t.Fatal(err)
	}
	var wg sync.WaitGroup
	results := make(chan error, 2)
	for _, name := range []string{"one", "two"} {
		wg.Add(1)
		go func(name string) {
			defer wg.Done()
			_, err := workspace.UpdateWorkflow(token, created.ID, cw.UpdateRequest{Name: name, Definition: definition, ExpectedRevision: 1}, syntheticWorkflowCatalog{})
			results <- err
		}(name)
	}
	wg.Wait()
	close(results)
	succeeded := 0
	for err := range results {
		if err == nil {
			succeeded++
			continue
		}
		var conflict *kernel.AppError
		if !errors.As(err, &conflict) || conflict.Status != kernel.CodeConflict {
			t.Fatalf("concurrent update returned unexpected error: %v", err)
		}
	}
	if succeeded != 1 {
		t.Fatalf("successful concurrent writes: %d", succeeded)
	}
}
