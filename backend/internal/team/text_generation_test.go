package team

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/operations"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

type teamTextTestBinder struct {
	base   operations.DomainBinder
	config generation.Config
}

func (b teamTextTestBinder) BindDomain(tx *gorm.DB) operations.Domain {
	return &teamTextTestDomain{Domain: b.base.BindDomain(tx), tx: tx, config: b.config}
}

type teamTextTestDomain struct {
	operations.Domain
	tx     *gorm.DB
	config generation.Config
}

func (d *teamTextTestDomain) TeamTextModel(key string) (generation.Config, int64, error) {
	if key != "fixture::model" {
		return generation.Config{}, 0, ErrGenerationMode
	}
	return d.config, 1, nil
}

func (d *teamTextTestDomain) AdmitTeamText(userID, canvasID, nodeID, operationID string, input generation.Input, revision int64) (*model.Task, generation.Input, error) {
	return operations.AdmitTeamText(d.Domain, func(userID, canvasID string, input generation.Input) (*model.Task, generation.Input, error) {
		raw, err := json.Marshal(input)
		if err != nil {
			return nil, generation.Input{}, err
		}
		operationKey, _ := input.Metadata["clientOperationId"].(string)
		task := &model.Task{ID: kernel.NewID(), UserID: userID, ProjectID: canvasID, Type: "canvas_text", Status: model.TaskStatusQueued, Prompt: input.Prompt, InputJSON: string(raw), ClientOperationID: &operationKey}
		if err := d.tx.Create(task).Error; err != nil {
			return nil, generation.Input{}, err
		}
		return task, input, nil
	}, userID, canvasID, nodeID, operationID, input, revision)
}

func TestTeamTextAdmissionAndOriginalResult(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	var calls atomic.Int32
	entered, release := make(chan struct{}), make(chan struct{})
	var releaseOnce sync.Once
	releaseSend := func() { releaseOnce.Do(func() { close(release) }) }
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		calls.Add(1)
		close(entered)
		<-release
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{"choices":[{"message":{"content":"保存的结果"}}]}`))
	}))
	defer func() { releaseSend(); server.Close() }()
	service, db, group, owner := fixture(t)
	if err := db.AutoMigrate(&model.TeamTextSubmission{}); err != nil {
		t.Fatal(err)
	}
	_, invite, err := service.Invite(group.ID, owner, RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	member, token, err := service.Join(invite, "text-editor", "编辑", "fixture-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	local := app.NewLocal(repository.New(db), t.TempDir())
	t.Cleanup(func() { _ = local.Close() })
	workspace := NewCanvasWorkspace(db, local.CanvasService(), local.ResourceService(), local)
	document := json.RawMessage(`{"id":"text-canvas","revision":0,"title":"文本","nodes":[{"id":"text-node","type":"text","title":"文本","metadata":{"model":"fixture::model","prompt":"测试文本"}}],"connections":[]}`)
	if _, err := workspace.CreateCanvas(token, document); err != nil {
		t.Fatal(err)
	}
	binder := teamTextTestBinder{base: local, config: generation.Config{APIFormat: "openai", InterfaceType: "chat-completion", BaseURL: server.URL, APIKey: "fixture-key", Model: "model", Count: "1"}}
	mediaGeneration := NewGeneration(db, local, local.TaskService())
	generator := mediaGeneration.WithTextBinder(binder)
	if _, ok := mediaGeneration.binder.BindDomain(nil).(operations.ModelCatalogReader); !ok {
		t.Fatal("text binder replaced the media model catalog")
	}
	if _, ok := mediaGeneration.binder.BindDomain(nil).(operations.ExternalGenerationAdmission); !ok {
		t.Fatal("text binder replaced media generation admission")
	}
	if _, ok := mediaGeneration.WithTextBinder(nil).binder.BindDomain(nil).(operations.ModelCatalogReader); !ok {
		t.Fatal("nil text binder did not preserve the original binder")
	}
	if _, err := generator.QuoteText(token, "text-canvas", "text-node", 100); !errors.Is(err, ErrGenerationPricing) {
		t.Fatalf("unpriced quote = %v", err)
	}
	if models, err := generator.TextModels(token); err != nil || len(models) != 0 {
		t.Fatalf("unpriced models = %+v %v", models, err)
	}
	if _, err := points.New(db).SaveTextRates(0, []points.TextRate{{ModelKey: "fixture::model", PointsPerCall: 7, MaxOutputTokens: 100}, {ModelKey: "fixture::unsupported", PointsPerCall: 1, MaxOutputTokens: 100}}, "owner"); err != nil {
		t.Fatal(err)
	}
	models, err := generator.TextModels(token)
	if err != nil || len(models) != 1 || models[0].ModelKey != "fixture::model" || models[0].PointsPerCall != 7 {
		t.Fatalf("supported models = %+v %v", models, err)
	}
	modelJSON, err := json.Marshal(models)
	if err != nil {
		t.Fatal(err)
	}
	for _, private := range []string{"fixture-key", server.URL, "apiCost", "fingerprint", "requestBody"} {
		if strings.Contains(string(modelJSON), private) {
			t.Fatalf("private model details exposed: %s", private)
		}
	}
	quote, err := generator.QuoteText(token, "text-canvas", "text-node", 100)
	if err != nil || quote.Pricing.Points != 7 || quote.Pricing.MaxOutputTokens != 100 {
		t.Fatalf("quote = %+v, %v", quote, err)
	}
	request := TextGenerationRequest{OperationID: "text-operation", CanvasID: quote.CanvasID, NodeID: quote.NodeID, CanvasRevision: quote.CanvasRevision, ConfigRevision: quote.ConfigRevision, RateRevision: quote.Pricing.RateRevision, MaxOutputTokens: quote.Pricing.MaxOutputTokens}
	if _, _, err := generator.SubmitText(token, request); !errors.Is(err, ErrGenerationFunds) {
		t.Fatalf("empty balance = %v", err)
	}
	if _, _, err := service.GrantPoints(group.ID, owner, "fund-text", 30, ""); err != nil {
		t.Fatal(err)
	}
	limit := int64(6)
	if err := service.SetMemberPointLimit(group.ID, member.ID, owner, &limit, 0); err != nil {
		t.Fatal(err)
	}
	if _, _, err := generator.SubmitText(token, request); !errors.Is(err, ErrGenerationQuota) {
		t.Fatalf("member limit = %v", err)
	}
	limit = 7
	if err := service.SetMemberPointLimit(group.ID, member.ID, owner, &limit, 1); err != nil {
		t.Fatal(err)
	}
	stale := request
	stale.RateRevision++
	if _, _, err := generator.SubmitText(token, stale); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("stale quote = %v", err)
	}
	var prepared generation.Input
	if err := db.Transaction(func(tx *gorm.DB) error {
		_, input, err := generator.inspectText(tx, member, request.CanvasID, request.NodeID, request.MaxOutputTokens)
		prepared = input
		return err
	}); err != nil {
		t.Fatal(err)
	}
	type submission struct {
		charge model.TeamGenerationCharge
		replay bool
		err    error
	}
	results := make(chan submission, 2)
	var start sync.WaitGroup
	start.Add(1)
	for range 2 {
		go func() {
			start.Wait()
			charge, replay, err := generator.SubmitText(token, request)
			results <- submission{charge, replay, err}
		}()
	}
	start.Done()
	first, second := <-results, <-results
	if first.err != nil || second.err != nil {
		t.Fatalf("concurrent admission failed: %v / %v", first.err, second.err)
	}
	if first.charge.ID != second.charge.ID || first.charge.TaskID != second.charge.TaskID || first.replay == second.replay {
		t.Fatalf("same operation returned inconsistent admissions: first=%+v second=%+v", first, second)
	}
	charge := first.charge
	if charge.MemberID != member.ID || charge.Kind != "text" || charge.Points != 7 {
		t.Fatalf("charge = %+v", charge)
	}
	readers := []string{}
	for _, role := range []string{RoleEditor, RoleViewer} {
		_, readerInvite, err := service.Invite(group.ID, owner, role, time.Now().Add(time.Hour))
		if err != nil {
			t.Fatal(err)
		}
		_, readerToken, err := service.Join(readerInvite, "reader-"+role, "同组成员", "fixture-passphrase")
		if err != nil {
			t.Fatal(err)
		}
		readers = append(readers, readerToken)
		status, err := generator.TextStatus(readerToken, charge.TaskID)
		if err != nil || status.Charge.ID != charge.ID {
			t.Fatalf("%s text status = %+v %v", role, status, err)
		}
		if _, err := generator.Cancel(context.Background(), readerToken, charge.TaskID); !errors.Is(err, ErrForbidden) {
			t.Fatalf("%s cancelled another member's task: %v", role, err)
		}
		if _, _, err := generator.RecoverTextResult(readerToken, charge.TaskID); !errors.Is(err, ErrForbidden) {
			t.Fatalf("%s recovered another member's result: %v", role, err)
		}
	}
	original, replay, err := generator.SubmitText(token, request)
	if err != nil || !replay || original.ID != charge.ID || original.TaskID != charge.TaskID {
		t.Fatalf("receipt replay = %+v %t %v", original, replay, err)
	}
	changed := request
	changed.MaxOutputTokens = 99
	if _, _, err := generator.SubmitText(token, changed); !errors.Is(err, ErrPointOperationConflict) {
		t.Fatalf("changed replay = %v", err)
	}
	if got, err := generator.TextByOperation(token, request.OperationID); err != nil || got.ID != charge.ID {
		t.Fatalf("operation lookup = %+v %v", got, err)
	}
	account, err := service.PointAccount(group.ID, owner)
	if err != nil || account.Account.Balance != 23 {
		t.Fatalf("balance = %+v %v", account, err)
	}
	if err := db.Model(&model.Task{}).Where("id = ?", charge.TaskID).Updates(map[string]any{"status": model.TaskStatusRunning}).Error; err != nil {
		t.Fatal(err)
	}
	operationDigest := sha256.Sum256([]byte(group.ID + "\x00" + request.OperationID))
	prepared.Metadata["clientOperationId"] = fmt.Sprintf("team-text:%x", operationDigest)
	ctx := generation.WithRuntime(context.Background(), generation.Runtime{Call: generation.CallMeta{UserID: group.ID, TaskID: charge.TaskID, ProjectID: charge.CanvasID, TaskType: "canvas_text", RequestKind: "create"}, StoryboardSkills: generator})
	if handled, err := generation.PrepareTeamTextInput(ctx, repository.New(db), &prepared); !handled || err != nil {
		t.Fatalf("prepare admitted input = %t %v", handled, err)
	}
	wire, _ := json.Marshal(map[string]any{"model": "model", "messages": []map[string]any{{"role": "user", "content": "测试文本"}}, "max_tokens": 100})
	upstream, err := http.NewRequestWithContext(ctx, http.MethodPost, generation.APIURL(server.URL, generation.ChatCompletionsPath), bytes.NewReader(wire))
	if err != nil {
		t.Fatal(err)
	}
	upstream.Header.Set("Content-Type", "application/json")
	upstream.Header.Set("Authorization", "Bearer fixture-key")
	type sendResult struct {
		handled bool
		err     error
	}
	sent := make(chan sendResult, 1)
	go func() {
		handled, _, _, err := generation.InterceptTeamText(upstream, repository.New(db), nil)
		sent <- sendResult{handled: handled, err: err}
	}()
	select {
	case <-entered:
	case <-time.After(10 * time.Second):
		t.Fatal("fake upstream was not reached")
	}
	if err := db.Model(&model.Task{}).Where("id = ?", charge.TaskID).Update("status", model.TaskStatusCancelled).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Transaction(func(tx *gorm.DB) error {
		return reconcileCharge(tx, charge)
	}); err != nil {
		t.Fatal(err)
	}
	var inFlight model.TeamGenerationCharge
	if err := db.First(&inFlight, "id = ?", charge.ID).Error; err != nil {
		t.Fatal(err)
	}
	var inFlightAccount model.TeamPointAccount
	if err := db.First(&inFlightAccount, "team_id = ?", group.ID).Error; err != nil {
		t.Fatal(err)
	}
	if inFlight.Status != "reserved" || inFlightAccount.Balance != 23 {
		t.Fatalf("in-flight cancellation: charge=%s balance=%d", inFlight.Status, inFlightAccount.Balance)
	}
	account, err = service.PointAccount(group.ID, owner)
	if err != nil || account.Account.Balance != 23 {
		t.Fatalf("in-flight account query: balance=%d err=%v", account.Account.Balance, err)
	}
	if _, err := service.ResolveGeneration(group.ID, charge.ID, owner, "refunded", "合成核对"); !errors.Is(err, ErrGenerationReview) {
		t.Fatalf("in-flight manual refund = %v", err)
	}
	for _, readerToken := range append(readers, token) {
		inFlightStatus, err := generator.TextStatus(readerToken, charge.TaskID)
		if err != nil || inFlightStatus.Outcome == nil || inFlightStatus.Outcome.Phase != "retrievable" || inFlightStatus.Outcome.Regenerate != "blocked" {
			t.Fatalf("in-flight status = %+v %v", inFlightStatus, err)
		}
	}
	if _, _, err := generator.RecoverTextResult(token, charge.TaskID); !errors.Is(err, ErrGenerationReview) {
		t.Fatalf("in-flight recovery = %v", err)
	}
	releaseSend()
	select {
	case result := <-sent:
		if !result.handled || result.err != nil || calls.Load() != 1 {
			t.Fatalf("fake upstream = %t %v calls=%d", result.handled, result.err, calls.Load())
		}
	case <-time.After(10 * time.Second):
		t.Fatal("fake upstream did not complete")
	}
	recovered, text, err := generator.RecoverTextResult(token, charge.TaskID)
	if err != nil || text != "保存的结果" || recovered.Status != "settled" || calls.Load() != 1 {
		t.Fatalf("recover = %+v %q %v calls=%d", recovered, text, err, calls.Load())
	}
	if again, text, err := generator.RecoverTextResult(token, charge.TaskID); err != nil || again.ID != charge.ID || text != "保存的结果" {
		t.Fatalf("recover replay = %+v %q %v", again, text, err)
	}
	for _, readerToken := range readers {
		status, err := generator.TextStatus(readerToken, charge.TaskID)
		if err != nil || status.Charge.ID != charge.ID || status.Task != model.TaskStatusSucceeded {
			t.Fatalf("completed text status = %+v %v", status, err)
		}
		if _, _, err := generator.RecoverTextResult(readerToken, charge.TaskID); !errors.Is(err, ErrForbidden) {
			t.Fatalf("reader recovered completed text: %v", err)
		}
	}
	other, err := service.Create(owner.WorkspaceID, "其他团队")
	if err != nil {
		t.Fatal(err)
	}
	_, otherInvite, err := service.Invite(other.ID, owner, RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, otherToken, err := service.Join(otherInvite, "other-editor", "其他", "fixture-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := generator.QuoteText(otherToken, "text-canvas", "text-node", 100); err == nil {
		t.Fatal("other team quoted the canvas")
	}
	if _, err := generator.TextByOperation(otherToken, request.OperationID); err == nil {
		t.Fatal("other team read the operation")
	}
	if _, err := generator.TextStatus(otherToken, charge.TaskID); err == nil {
		t.Fatal("other team read the task status")
	}
	if _, _, err := generator.RecoverTextResult(otherToken, charge.TaskID); err == nil {
		t.Fatal("other team recovered the result")
	}
}
