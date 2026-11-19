package team

import (
	"context"
	"crypto/sha256"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

func TestValidateStoryboardSkillSendTx(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
	members, db, group, owner := fixture(t)
	join := func(login, role string) (model.TeamMember, string) {
		t.Helper()
		_, invite, err := members.Invite(group.ID, owner, role, time.Now().Add(time.Hour))
		if err != nil {
			t.Fatal(err)
		}
		member, token, err := members.Join(invite, login, login, "fixture-password")
		if err != nil {
			t.Fatal(err)
		}
		return member, token
	}
	_, adminToken := join("guard-admin", RoleAdmin)
	member, token := join("guard-editor", RoleEditor)
	other, _ := join("guard-other", RoleEditor)
	dataDir := t.TempDir()
	local := app.NewLocal(repository.New(db), dataDir)
	t.Cleanup(func() { _ = local.Close() })
	config, _ := json.Marshal(map[string]any{"textModel": "fixture::model", "channels": []any{map[string]any{"id": "fixture", "enabled": true, "baseUrl": "http://127.0.0.1:1", "apiKey": "fixture-key", "apiFormat": "openai", "models": []string{"model"}, "modelProfiles": []any{map[string]any{"model": "model", "capability": "text", "protocol": "chat-completion"}}}}})
	if err := local.SaveLocalModelConfig(config); err != nil {
		t.Fatal(err)
	}
	installed := installStoryboardFixtureSkill(t, local.SkillsDomain(), group.ID, "合成分镜技能", true)
	generator := NewGeneration(db, local, local.TaskService()).WithTextBinder(local.TeamTextDomainBinder())
	grantRequest := TeamSkillMutation{MemberID: member.ID, SkillID: installed.SkillID, VersionID: installed.VersionID, ContentHash: installed.ContentHash}
	if _, err := generator.GrantTeamSkill(adminToken, grantRequest); err != nil {
		t.Fatal(err)
	}
	workspace := NewCanvasWorkspace(db, local.CanvasService(), local.ResourceService(), local)
	document, _ := json.Marshal(map[string]any{"id": "guard-canvas", "revision": 0, "title": "合成画布", "nodes": []any{map[string]any{"id": "script", "type": "script", "metadata": map[string]any{"model": "fixture::model", "prompt": "合成剧情 @[skill:" + installed.SkillID + "]", "storyboardShotCount": "1", "storyboardShotDuration": "5", "storyboard": map[string]any{"rows": []any{}}}}, map[string]any{"id": "style", "type": "text", "title": "画风", "metadata": map[string]any{"workflowKind": "styleboard", "stylePresetId": "animation", "content": "动画"}}}, "connections": []any{}})
	if _, err := workspace.CreateCanvas(token, document); err != nil {
		t.Fatal(err)
	}
	if _, err := points.New(db).SaveTextRates(0, []points.TextRate{{ModelKey: "fixture::model", PointsPerCall: 7, MaxOutputTokens: 100}}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, _, err := members.GrantPoints(group.ID, owner, "guard-fund", 20, ""); err != nil {
		t.Fatal(err)
	}
	quote, err := generator.QuoteStoryboard(token, "guard-canvas", "script", "fixture::model", 100)
	if err != nil {
		t.Fatal(err)
	}
	request := storyboardSkillRequest("guard-operation", quote)
	receipt, _, err := generator.SubmitStoryboard(token, request)
	if err != nil {
		t.Fatal(err)
	}
	if err := db.Model(&model.Task{}).Where("id = ?", receipt.TaskID).Update("status", model.TaskStatusRunning).Error; err != nil {
		t.Fatal(err)
	}
	var charge model.TeamGenerationCharge
	var task model.Task
	var run model.TeamCanvasStoryboardRun
	var grant model.TeamSkillGrant
	if err := db.Where("task_id = ?", receipt.TaskID).First(&charge).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Where("id = ?", receipt.TaskID).First(&task).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Where("task_id = ?", receipt.TaskID).First(&run).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Where("team_id = ? AND member_id = ? AND skill_id = ?", group.ID, member.ID, installed.SkillID).First(&grant).Error; err != nil {
		t.Fatal(err)
	}
	key := fmt.Sprintf("team-storyboard:%x", sha256.Sum256([]byte(charge.TeamID+"\x00"+charge.OperationID)))
	type snapshot struct {
		Charge     model.TeamGenerationCharge
		Task       model.Task
		Run        model.TeamCanvasStoryboardRun
		Grant      model.TeamSkillGrant
		Member     model.TeamMember
		Submission model.TeamTextSubmission
		Account    model.TeamPointAccount
		Canvas     model.CanvasProject
	}
	readSnapshot := func() snapshot {
		t.Helper()
		var value snapshot
		for _, item := range []struct {
			target any
			query  string
			id     string
		}{
			{&value.Charge, "id = ?", charge.ID}, {&value.Task, "id = ?", task.ID}, {&value.Run, "id = ?", run.ID}, {&value.Grant, "id = ?", grant.ID}, {&value.Member, "id = ?", member.ID}, {&value.Submission, "task_id = ?", task.ID}, {&value.Account, "team_id = ?", group.ID}, {&value.Canvas, "id = ?", charge.CanvasID},
		} {
			if err := db.Where(item.query, item.id).First(item.target).Error; err != nil {
				t.Fatal(err)
			}
		}
		return value
	}
	before := readSnapshot()
	validate := func(candidate model.TeamGenerationCharge, candidateTask model.Task, operationKey string) error {
		return db.Transaction(func(tx *gorm.DB) error {
			return generator.ValidateStoryboardSkillSendTx(context.Background(), tx, candidate, candidateTask, operationKey)
		})
	}
	if err := generator.ValidateStoryboardSkillSendTx(context.Background(), db, charge, task, key); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("unbound database accepted: %v", err)
	}
	for range 2 {
		if err := validate(charge, task, key); err != nil {
			t.Fatalf("unchanged snapshot rejected: %v", err)
		}
	}
	if after := readSnapshot(); !reflect.DeepEqual(before, after) {
		t.Fatal("successful validation changed the frozen task, authorization or ledger")
	}
	for name, mutate := range map[string]func(*model.TeamGenerationCharge, *model.Task, *string){
		"team":       func(c *model.TeamGenerationCharge, _ *model.Task, _ *string) { c.TeamID = "other-team" },
		"member":     func(c *model.TeamGenerationCharge, _ *model.Task, _ *string) { c.MemberID = other.ID },
		"operation":  func(c *model.TeamGenerationCharge, _ *model.Task, _ *string) { c.OperationID = "other-operation" },
		"key":        func(_ *model.TeamGenerationCharge, _ *model.Task, k *string) { *k = "team-storyboard:invalid" },
		"charge":     func(c *model.TeamGenerationCharge, _ *model.Task, _ *string) { c.ID = "other-charge" },
		"task":       func(_ *model.TeamGenerationCharge, item *model.Task, _ *string) { item.ID = "other-task" },
		"task owner": func(_ *model.TeamGenerationCharge, item *model.Task, _ *string) { item.UserID = "other-team" },
		"canvas":     func(c *model.TeamGenerationCharge, _ *model.Task, _ *string) { c.CanvasID = "other-canvas" },
		"node":       func(c *model.TeamGenerationCharge, _ *model.Task, _ *string) { c.NodeID = "other-node" },
		"run number": func(_ *model.TeamGenerationCharge, item *model.Task, _ *string) { item.RouteRun++ },
		"task state": func(_ *model.TeamGenerationCharge, item *model.Task, _ *string) {
			item.Status = model.TaskStatusSucceeded
		},
		"charge state": func(c *model.TeamGenerationCharge, _ *model.Task, _ *string) { c.Status = "settled" },
	} {
		t.Run(name, func(t *testing.T) {
			candidate, candidateTask, operationKey := charge, task, key
			mutate(&candidate, &candidateTask, &operationKey)
			if err := validate(candidate, candidateTask, operationKey); err == nil {
				t.Fatalf("mismatched %s accepted", name)
			}
		})
	}
	rollback := errors.New("rollback fixture mutation")
	changed := func(name string, mutate func(*gorm.DB) error) {
		t.Helper()
		err := db.Transaction(func(tx *gorm.DB) error {
			if err := mutate(tx); err != nil {
				return err
			}
			if err := generator.ValidateStoryboardSkillSendTx(context.Background(), tx, charge, task, key); err == nil {
				t.Errorf("%s accepted", name)
			}
			return rollback
		})
		if !errors.Is(err, rollback) {
			t.Fatalf("%s: %v", name, err)
		}
	}
	for _, field := range []string{"member_id", "operation_id", "canvas_id", "node_id", "charge_id", "task_id", "context_hash", "rows_hash"} {
		field := field
		changed("run "+field, func(tx *gorm.DB) error {
			return tx.Model(&model.TeamCanvasStoryboardRun{}).Where("id = ?", run.ID).UpdateColumn(field, "changed").Error
		})
	}
	changed("applied run", func(tx *gorm.DB) error {
		return tx.Model(&model.TeamCanvasStoryboardRun{}).Where("id = ?", run.ID).UpdateColumn("applied_revision", 2).Error
	})
	changed("missing run", func(tx *gorm.DB) error {
		return tx.Where("id = ?", run.ID).Delete(&model.TeamCanvasStoryboardRun{}).Error
	})
	changed("member disabled", func(tx *gorm.DB) error {
		return tx.Model(&model.TeamMember{}).Where("id = ?", member.ID).UpdateColumn("active", false).Error
	})
	changed("member role changed and restored", func(tx *gorm.DB) error {
		return tx.Model(&model.TeamMember{}).Where("id = ?", member.ID).Updates(map[string]any{"role": RoleEditor, "updated_at": member.UpdatedAt.Add(time.Second)}).Error
	})
	changed("skill version changed", func(tx *gorm.DB) error {
		return tx.Model(&model.Skill{}).Where("id = ?", installed.SkillID).Update("current_version_id", "other-version").Error
	})
	changed("skill private ownership changed", func(tx *gorm.DB) error {
		return tx.Model(&model.Skill{}).Where("id = ?", installed.SkillID).Update("owner_id", "other-team").Error
	})
	changed("file digest changed", func(tx *gorm.DB) error {
		return tx.Model(&model.SkillFile{}).Where("skill_version_id = ? AND path = ?", installed.VersionID, "references/story.md").Update("sha256", strings.Repeat("a", 64)).Error
	})
	changed("unknown send state", func(tx *gorm.DB) error {
		return tx.Model(&model.TeamTextSubmission{}).Where("task_id = ?", task.ID).Update("state", model.TeamTextUnknown).Error
	})
	err = db.Transaction(func(tx *gorm.DB) error {
		if err := tx.Model(&model.TeamSkillGrant{}).Where("id = ?", grant.ID).Updates(map[string]any{"active": false, "revision": 2}).Error; err != nil {
			return err
		}
		if err := generator.ValidateStoryboardSkillSendTx(context.Background(), tx, charge, task, key); err == nil {
			t.Error("revoked grant accepted")
		}
		if err := tx.Model(&model.TeamSkillGrant{}).Where("id = ?", grant.ID).Updates(map[string]any{"active": true, "revision": 3}).Error; err != nil {
			return err
		}
		if err := generator.ValidateStoryboardSkillSendTx(context.Background(), tx, charge, task, key); err == nil {
			t.Error("regranted old snapshot accepted")
		}
		return rollback
	})
	if !errors.Is(err, rollback) {
		t.Fatal(err)
	}
	var version model.SkillVersion
	if err := db.Where("id = ?", installed.VersionID).First(&version).Error; err != nil {
		t.Fatal(err)
	}
	archivePath := filepath.Join(dataDir, "skill-packages", filepath.FromSlash(version.PackageKey))
	original, err := os.ReadFile(archivePath)
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(archivePath, []byte("corrupt synthetic archive"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := validate(charge, task, key); err == nil {
		t.Error("changed archive accepted")
	}
	if err := os.WriteFile(archivePath, original, 0o600); err != nil {
		t.Fatal(err)
	}
	if err := validate(charge, task, key); err != nil {
		t.Fatalf("restored synthetic archive rejected: %v", err)
	}
	if after := readSnapshot(); !reflect.DeepEqual(before, after) {
		t.Fatal("failed validation altered the frozen task, authorization or ledger")
	}
}
