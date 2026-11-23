package team

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"strings"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/operations"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

func TestTeamCharacterMediaSendFence(t *testing.T) {
	members, db, group, owner := fixture(t)
	_, invite, err := members.Invite(group.ID, owner, RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	member, _, err := members.Join(invite, "character-media-editor", "fixture", "fixture-password")
	if err != nil {
		t.Fatal(err)
	}
	local := app.NewLocal(repository.New(db), t.TempDir())
	t.Cleanup(func() { _ = local.Close() })
	config := []byte(`{"imageModel":"fixture::image","channels":[{"id":"fixture","enabled":true,"baseUrl":"https://example.invalid/v1","apiKey":"fixture-only","models":["image"],"modelProfiles":[{"model":"image","capability":"image","protocol":"openai-image"}]}]}`)
	if err := local.SaveLocalModelConfig(config); err != nil {
		t.Fatal(err)
	}
	picture := artCritiqueTestPNG(t, 12)
	image, err := local.ResourceService().UploadLocalFile(group.ID, "fixture.png", int64(len(picture)), "image", 2, 2, 0, bytes.NewReader(picture))
	if err != nil {
		t.Fatal(err)
	}
	document := map[string]any{"nodes": []any{
		map[string]any{"id": "character-node", "type": "image", "metadata": map[string]any{"workflowKind": "character", "characterAssetId": "character"}},
		map[string]any{"id": "target", "type": "image", "metadata": map[string]any{"model": "fixture::image", "prompt": "绘制 @[node:character-node]", "size": "1024x1024", "quality": "standard", "count": "1", "taskId": "task", "taskClientOperationId": "fixture-task-operation", "status": "loading"}},
	}, "connections": []any{map[string]any{"fromNodeId": "character-node", "toNodeId": "target"}}}
	raw, err := json.Marshal(document)
	if err != nil {
		t.Fatal(err)
	}
	for _, row := range []any{
		&model.CanvasProject{ID: "canvas", UserID: group.ID, Revision: 1, PayloadJSON: string(raw)},
		&model.Asset{ID: "character", UserID: group.ID, Title: "林默", Kind: "entity", Category: model.AssetCategoryCharacter, PrimaryVersionID: "v1"},
		&model.AssetVersion{ID: "v1", AssetID: "character", Version: 1, DefinitionJSON: `{"role":"原始设定"}`},
		&model.AssetVersion{ID: "v2", AssetID: "character", Version: 2, DefinitionJSON: `{"role":"新设定"}`},
		&model.AssetRepresentation{ID: "appearance", TaskID: "appearance-task", AssetVersionID: "v1", ResourceID: image.ID, Role: "primary", MediaType: "image"},
	} {
		if err := db.Create(row).Error; err != nil {
			t.Fatal(err)
		}
	}
	g := NewGeneration(db, local, local.TaskService())
	var task model.Task
	var charge model.TeamGenerationCharge
	var frozen *model.TeamMediaCharacterContext
	err = db.Transaction(func(tx *gorm.DB) error {
		domain := local.BindDomain(tx)
		targets, err := operations.GenerationTargets(domain, document, []string{"target"})
		if err != nil {
			return err
		}
		target := targets[0]
		resources := &characterMediaResources{tx: tx, domain: local.TeamTextDomainBinder().BindDomain(tx), teamID: group.ID}
		frozen, err = prepareCharacterMediaPlan(resources, "canvas", document, target, nil, false, 2)
		if err != nil {
			return err
		}
		choice, err := domain.ResolveAssistantGenerationModel("image", "fixture::image")
		if err != nil {
			return err
		}
		charge = model.TeamGenerationCharge{TeamID: group.ID, MemberID: member.ID, CanvasID: "canvas", NodeID: "target", TaskID: "task", OperationID: "fixture-operation", Status: "reserved", Kind: "image", ModelKey: "fixture::image", RouteRun: 1, ConfigRevision: choice.Revision}
		frozen.ProofHash, err = teamMediaCharacterProofHash(charge, frozen)
		if err != nil {
			return err
		}
		charge.MediaCharacterProofHash = frozen.ProofHash
		target.Prompt, target.TeamCharacterContext = frozen.EffectivePrompt, frozen
		input, err := operations.BuildGenerationTaskInput(group.ID, target, nil, map[string]any{"model": "image", "interfaceType": "openai-image"}, repository.New(tx).Resource)
		if err != nil {
			return err
		}
		input["metadata"].(map[string]any)["clientOperationId"] = "fixture-task-operation"
		encoded, err := json.Marshal(input)
		if err != nil {
			return err
		}
		operation := "fixture-task-operation"
		task = model.Task{ID: "task", UserID: group.ID, ProjectID: "canvas", Type: "canvas_image", Status: model.TaskStatusRunning, RouteRun: 1, Prompt: strings.TrimSpace(frozen.EffectivePrompt), ClientOperationID: &operation, InputJSON: string(encoded)}
		return tx.Create(&task).Error
	})
	if err != nil {
		t.Fatal(err)
	}
	if err := g.ValidateTeamMediaCharacterSendTx(context.Background(), db, charge, task, frozen); err == nil {
		t.Fatal("nontransactional validation succeeded")
	}
	check := func(tx *gorm.DB, candidate model.Task) error {
		return g.ValidateTeamMediaCharacterSendTx(context.Background(), tx, charge, candidate, frozen)
	}
	if err := db.Transaction(func(tx *gorm.DB) error { return check(tx, task) }); err != nil {
		t.Fatalf("unchanged frozen request rejected: %v", err)
	}
	settled := charge
	settled.Status = "settled"
	if err := db.Transaction(func(tx *gorm.DB) error {
		return g.ValidateTeamMediaCharacterSendTx(context.Background(), tx, settled, task, frozen)
	}); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("settled charge was allowed to send: %v", err)
	}
	rollback := errors.New("roll back synthetic change")
	for name, mutate := range map[string]func(*gorm.DB) error{
		"member demoted": func(tx *gorm.DB) error {
			return tx.Model(&model.TeamMember{}).Where("id = ?", member.ID).Update("role", RoleViewer).Error
		},
		"member disabled": func(tx *gorm.DB) error {
			return tx.Model(&model.TeamMember{}).Where("id = ?", member.ID).Update("active", false).Error
		},
		"character version changed": func(tx *gorm.DB) error {
			return tx.Model(&model.Asset{}).Where("id = ?", "character").Update("primary_version_id", "v2").Error
		},
		"character definition changed": func(tx *gorm.DB) error {
			return tx.Model(&model.AssetVersion{}).Where("id = ?", "v1").Update("definition_json", `{"role":"已变更"}`).Error
		},
		"reference owner changed": func(tx *gorm.DB) error {
			return tx.Model(&model.Resource{}).Where("id = ?", image.ID).Update("user_id", "other-team").Error
		},
	} {
		t.Run(name, func(t *testing.T) {
			err := db.Transaction(func(tx *gorm.DB) error {
				if err := mutate(tx); err != nil {
					return err
				}
				if err := check(tx, task); !errors.Is(err, ErrGenerationChanged) {
					t.Fatalf("changed evidence accepted: %v", err)
				}
				return rollback
			})
			if !errors.Is(err, rollback) {
				t.Fatal(err)
			}
		})
	}
	changedTask := task
	changedTask.InputJSON += " "
	if err := db.Transaction(func(tx *gorm.DB) error { return check(tx, changedTask) }); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("changed task input accepted: %v", err)
	}
	changedPicture := append([]byte(nil), picture...)
	changedPicture[len(changedPicture)-1] ^= 1
	if _, err := local.ResourceService().WriteObject(image, "", bytes.NewReader(changedPicture)); err != nil {
		t.Fatal(err)
	}
	if err := db.Transaction(func(tx *gorm.DB) error { return check(tx, task) }); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("changed reference bytes accepted: %v", err)
	}
	if _, err := local.ResourceService().WriteObject(image, "", bytes.NewReader(picture)); err != nil {
		t.Fatal(err)
	}
	if err := db.Transaction(func(tx *gorm.DB) error { return check(tx, task) }); err != nil {
		t.Fatalf("restored reference rejected: %v", err)
	}
}
