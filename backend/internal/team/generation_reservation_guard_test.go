package team

import (
	"encoding/json"
	"errors"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/repository"
	"infinite-canvas/backend/internal/taskruntime"
)

func TestTeamGenerationRequiresOriginalChargeResolution(t *testing.T) {
	members, db, group, owner := fixture(t)
	_, invitation, err := members.Invite(group.ID, owner, RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, token, err := members.Join(invitation, "charge-editor", "编辑", "a-secure-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	appService := app.NewLocal(repository.New(db), t.TempDir())
	t.Cleanup(func() { _ = appService.Close() })
	if err := appService.SaveLocalModelConfig([]byte(`{"videoModel":"test::video","channels":[{"id":"test","enabled":true,"baseUrl":"https://example.invalid/v1","apiKey":"test-only","models":["video"],"modelProfiles":[{"model":"video","capability":"video","protocol":"newapi-channel-2"}]}]}`)); err != nil {
		t.Fatal(err)
	}
	workspace := NewCanvasWorkspace(db, appService.CanvasService(), appService.ResourceService(), appService)
	document := json.RawMessage(`{"id":"charge-canvas","revision":0,"title":"视频","nodes":[{"id":"shot","type":"video","title":"镜头","metadata":{"model":"test::video","prompt":"fixture","seconds":"5","vquality":"720p","generateAudio":false}}],"connections":[]}`)
	if _, err := workspace.CreateCanvas(token, document); err != nil {
		t.Fatal(err)
	}
	if _, err := points.New(db).Save(0, []points.Rate{{ModelKey: "test::video", Resolution: "720p", PointsPerSecond: 3}}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, _, err := members.GrantPoints(group.ID, owner, "fixture-fund", 100, ""); err != nil {
		t.Fatal(err)
	}
	generator := NewGeneration(db, appService, appService.TaskService())
	quote, err := generator.Quote(token, "charge-canvas", "shot")
	if err != nil {
		t.Fatal(err)
	}
	first := GenerationRequest{OperationID: "original", CanvasID: quote.CanvasID, NodeID: quote.NodeID, CanvasRevision: quote.CanvasRevision, ConfigRevision: quote.ConfigRevision, RateRevision: quote.Pricing.RateRevision}
	original, replayed, err := generator.Submit(token, first)
	if err != nil || replayed || original.Status != "reserved" {
		t.Fatalf("original submission: %+v %v %v", original, replayed, err)
	}
	if err := db.Model(&model.Task{}).Where("id = ?", original.TaskID).Updates(map[string]any{"status": model.TaskStatusFailed, "stage": taskruntime.StageRequestNotSent, "error": "synthetic preparation failure"}).Error; err != nil {
		t.Fatal(err)
	}
	newQuote, err := generator.Quote(token, "charge-canvas", "shot")
	if err != nil {
		t.Fatal(err)
	}
	next := GenerationRequest{OperationID: "new-intent", CanvasID: newQuote.CanvasID, NodeID: newQuote.NodeID, CanvasRevision: newQuote.CanvasRevision, ConfigRevision: newQuote.ConfigRevision, RateRevision: newQuote.Pricing.RateRevision}
	if _, _, err := generator.Submit(token, next); !errors.Is(err, ErrGenerationReview) {
		t.Fatalf("new purchase accepted while original charge reserved: %v", err)
	}
	var charges, tasks int64
	if err := db.Model(&model.TeamGenerationCharge{}).Where("team_id = ?", group.ID).Count(&charges).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Model(&model.Task{}).Where("user_id = ?", group.ID).Count(&tasks).Error; err != nil {
		t.Fatal(err)
	}
	var account model.TeamPointAccount
	if err := db.First(&account, "team_id = ?", group.ID).Error; err != nil || charges != 1 || tasks != 1 || account.Balance != 85 {
		t.Fatalf("blocked purchase changed state: charges=%d tasks=%d balance=%d err=%v", charges, tasks, account.Balance, err)
	}
	status, err := generator.Status(token, original.ID)
	if err != nil || status.Charge.Status != "refunded" {
		t.Fatalf("proven unsent operation not refunded: %+v %v", status, err)
	}
	newQuote, err = generator.Quote(token, "charge-canvas", "shot")
	if err != nil {
		t.Fatal(err)
	}
	next.CanvasRevision, next.ConfigRevision, next.RateRevision = newQuote.CanvasRevision, newQuote.ConfigRevision, newQuote.Pricing.RateRevision
	second, replayed, err := generator.Submit(token, next)
	if err != nil || replayed || second.TaskID == original.TaskID || second.Status != "reserved" {
		t.Fatalf("resolved original did not allow a new confirmed operation: %+v %v %v", second, replayed, err)
	}
	again, replayed, err := generator.Submit(token, first)
	if err != nil || !replayed || again.ID != original.ID {
		t.Fatalf("original operation replay was blocked or changed: %+v %v %v", again, replayed, err)
	}
}
