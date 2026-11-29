package handler

import (
	"bytes"
	"encoding/base64"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/database"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/repository"
	"infinite-canvas/backend/internal/team"
)

func TestTeamGenerationAPIHidesCostsAndEnforcesScope(t *testing.T) {
	dir := t.TempDir()
	db, err := database.Open(database.Config{Driver: "sqlite", DSN: filepath.Join(dir, "team.db")})
	if err != nil {
		t.Fatal(err)
	}
	if err := database.ConfigurePool(db); err != nil {
		t.Fatal(err)
	}
	conn, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = conn.Close() })
	if err := database.MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&model.Workspace{ID: "owner", Name: "owner"}).Error; err != nil {
		t.Fatal(err)
	}
	service := team.New(db)
	owner := team.Principal{WorkspaceID: "owner"}
	group, err := service.Create("owner", "team")
	if err != nil {
		t.Fatal(err)
	}
	other, err := service.Create("owner", "other")
	if err != nil {
		t.Fatal(err)
	}
	join := func(teamID, login, role string) string {
		t.Helper()
		_, invitation, err := service.Invite(teamID, owner, role, time.Now().Add(time.Hour))
		if err != nil {
			t.Fatal(err)
		}
		_, token, err := service.Join(invitation, login, login, "a-secure-passphrase")
		if err != nil {
			t.Fatal(err)
		}
		return token
	}
	editor := join(group.ID, "editor", team.RoleEditor)
	otherEditor := join(group.ID, "other-editor", team.RoleEditor)
	admin := join(group.ID, "admin", team.RoleAdmin)
	viewer := join(group.ID, "viewer", team.RoleViewer)
	outsider := join(other.ID, "outsider", team.RoleEditor)
	appService := app.NewLocal(repository.New(db), dir)
	t.Cleanup(func() { _ = appService.Close() })
	if err := appService.SaveLocalModelConfig([]byte(`{"videoModel":"test::video","channels":[{"id":"test","enabled":true,"baseUrl":"https://example.invalid/v1","apiKey":"test-only","models":["video"],"modelProfiles":[{"model":"video","capability":"video","protocol":"newapi-channel-2"}]}]}`)); err != nil {
		t.Fatal(err)
	}
	pricing := points.New(db)
	if _, err := pricing.Save(0, []points.Rate{{ModelKey: "test::video", Resolution: "720p", PointsPerSecond: 27, APICostMicros: 550000}}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, err := pricing.SaveImageRates(0, []points.ImageRate{{ModelKey: "test::image", Size: "1024x1024", Quality: "standard", PointsPerImage: 8, APICostMicros: 400000}}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, err := pricing.SaveAudioRates(0, []points.AudioRate{{ModelKey: "test::speech", Voice: "alloy", Format: "wav", PointsPerThousand: 1000, APICostMicrosPerThousand: 200000}}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, _, err := service.GrantPoints(group.ID, owner, "fund", 500, ""); err != nil {
		t.Fatal(err)
	}
	workspace := team.NewCanvasWorkspace(db, appService.CanvasService(), appService.ResourceService(), appService)
	if _, err := workspace.CreateCanvas(editor, json.RawMessage(`{"id":"canvas","revision":0,"title":"视频","nodes":[{"id":"node","type":"video","title":"片段","metadata":{"model":"test::video","prompt":"scene","seconds":"15","vquality":"720p","generateAudio":false}}],"connections":[]}`)); err != nil {
		t.Fatal(err)
	}
	router := TeamMemberHandler(service, pricing, workspace, team.NewGeneration(db, appService, appService.TaskService()), nil, "owner")
	call := func(method, path, token string, payload any) *httptest.ResponseRecorder {
		t.Helper()
		body, err := json.Marshal(payload)
		if err != nil {
			t.Fatal(err)
		}
		req := httptest.NewRequest(method, path, bytes.NewReader(body))
		req.Header.Set("Content-Type", "application/json")
		if token != "" {
			req.Header.Set("Authorization", "Bearer "+token)
		}
		res := httptest.NewRecorder()
		router.ServeHTTP(res, req)
		return res
	}
	for _, identity := range []string{editor, viewer} {
		version := call("GET", "/api/team/canvases/canvas/revision", identity, nil)
		if version.Code != http.StatusOK || !strings.Contains(version.Body.String(), `"revision":1`) || strings.Contains(version.Body.String(), "nodes") {
			t.Fatalf("canvas revision: %d %s", version.Code, version.Body.String())
		}
	}
	if version := call("GET", "/api/team/canvases/canvas/revision", outsider, nil); version.Code != http.StatusNotFound {
		t.Fatalf("foreign team read revision: %d %s", version.Code, version.Body.String())
	}
	if version := call("GET", "/api/team/canvases/canvas/revision", "", nil); version.Code != http.StatusUnauthorized {
		t.Fatalf("anonymous read revision: %d %s", version.Code, version.Body.String())
	}
	rates := call("GET", "/api/team/point-rates", viewer, nil)
	if rates.Code != http.StatusOK || !strings.Contains(rates.Body.String(), `"pointsPerSecond":27`) || strings.Contains(rates.Body.String(), "550000") || strings.Contains(rates.Body.String(), "apiCost") {
		t.Fatalf("member rates exposed cost or omitted points: %d %s", rates.Code, rates.Body.String())
	}
	for _, item := range []struct{ path, points, cost string }{
		{"/api/team/image-point-rates", `"pointsPerImage":8`, "400000"},
		{"/api/team/audio-point-rates", `"pointsPerThousand":1000`, "200000"},
	} {
		response := call("GET", item.path, viewer, nil)
		if response.Code != http.StatusOK || !strings.Contains(response.Body.String(), item.points) || strings.Contains(response.Body.String(), item.cost) || strings.Contains(response.Body.String(), "apiCost") {
			t.Fatalf("member media rate: %d %s", response.Code, response.Body.String())
		}
		if response := call("GET", item.path, "", nil); response.Code != http.StatusUnauthorized {
			t.Fatalf("anonymous rate access: %d", response.Code)
		}
	}
	if result := call("GET", "/api/teams/"+group.ID+"/generation-costs", editor, nil); result.Code != http.StatusNotFound {
		t.Fatalf("member listener exposes owner costs: %d %s", result.Code, result.Body.String())
	}
	if result := call("POST", "/api/teams/"+group.ID+"/generation-costs/charge/resolution", editor, map[string]string{"status": "refunded", "note": "fixture"}); result.Code != http.StatusNotFound {
		t.Fatalf("member listener exposes owner review: %d %s", result.Code, result.Body.String())
	}
	payload := map[string]string{"canvasId": "canvas", "nodeId": "node"}
	for _, identity := range []string{"", viewer, outsider} {
		if result := call("POST", "/api/team/generation/quote", identity, payload); result.Code == http.StatusOK {
			t.Fatalf("unauthorized quote accepted: %s", result.Body.String())
		}
	}
	result := call("POST", "/api/team/generation/quote", editor, payload)
	if result.Code != http.StatusOK {
		t.Fatalf("quote: %d %s", result.Code, result.Body.String())
	}
	var quote struct {
		Data team.GenerationQuote `json:"data"`
	}
	if err := json.Unmarshal(result.Body.Bytes(), &quote); err != nil || quote.Data.Pricing.Points != 405 {
		t.Fatalf("quote: %s %v", result.Body.String(), err)
	}
	request := team.GenerationRequest{OperationID: "fixture", CanvasID: "canvas", NodeID: "node", CanvasRevision: quote.Data.CanvasRevision, ConfigRevision: quote.Data.ConfigRevision, RateRevision: quote.Data.Pricing.RateRevision}
	member, err := service.Authenticate(editor)
	if err != nil {
		t.Fatal(err)
	}
	limit := int64(404)
	if err := service.SetMemberPointLimit(group.ID, member.ID, owner, &limit, 0); err != nil {
		t.Fatal(err)
	}
	limited := call("POST", "/api/team/generation/submit", editor, request)
	if limited.Code != http.StatusBadRequest || !strings.Contains(limited.Body.String(), "成员累计生成积分上限") {
		t.Fatalf("generation above member limit: %d %s", limited.Code, limited.Body.String())
	}
	limit = 405
	if err := service.SetMemberPointLimit(group.ID, member.ID, owner, &limit, 1); err != nil {
		t.Fatal(err)
	}
	stale := request
	stale.RateRevision++
	staleResult := call("POST", "/api/team/generation/submit", editor, stale)
	if staleResult.Code != http.StatusConflict || !strings.Contains(staleResult.Body.String(), `"reason":"team_generation_changed"`) {
		t.Fatalf("stale quote: %d %s", staleResult.Code, staleResult.Body.String())
	}
	var tasks, charges int64
	if err := db.Model(&model.Task{}).Count(&tasks).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Model(&model.TeamGenerationCharge{}).Count(&charges).Error; err != nil {
		t.Fatal(err)
	}
	before, err := service.PointAccount(group.ID, owner)
	if err != nil || before.Account.Balance != 500 || tasks != 0 || charges != 0 {
		t.Fatalf("stale quote changed balance or created work: balance=%+v tasks=%d charges=%d error=%v", before.Account, tasks, charges, err)
	}
	newQuote := call("POST", "/api/team/generation/quote", editor, payload)
	var unchanged struct {
		Data team.GenerationQuote `json:"data"`
	}
	if err := json.Unmarshal(newQuote.Body.Bytes(), &unchanged); err != nil || newQuote.Code != http.StatusOK || unchanged.Data.CanvasRevision != quote.Data.CanvasRevision {
		t.Fatalf("stale quote changed canvas: %d %s %v", newQuote.Code, newQuote.Body.String(), err)
	}
	submitted := call("POST", "/api/team/generation/submit", editor, request)
	if submitted.Code != http.StatusOK {
		t.Fatalf("submit: %d %s", submitted.Code, submitted.Body.String())
	}
	var receipt struct {
		Data struct {
			Charge model.TeamGenerationCharge `json:"charge"`
		} `json:"data"`
	}
	if err := json.Unmarshal(submitted.Body.Bytes(), &receipt); err != nil || receipt.Data.Charge.ID == "" {
		t.Fatalf("receipt: %s %v", submitted.Body.String(), err)
	}
	replayed := call("POST", "/api/team/generation/submit", editor, request)
	if replayed.Code != http.StatusOK || !strings.Contains(replayed.Body.String(), `"replayed":true`) {
		t.Fatalf("replay: %d %s", replayed.Code, replayed.Body.String())
	}
	usage := call("GET", "/api/team/points/usage", editor, nil)
	if usage.Code != http.StatusOK || !strings.Contains(usage.Body.String(), `"reserved":405`) {
		t.Fatalf("editor usage: %d %s", usage.Code, usage.Body.String())
	}
	viewerUsage := call("GET", "/api/team/points/usage", viewer, nil)
	if viewerUsage.Code != http.StatusOK || strings.Contains(viewerUsage.Body.String(), receipt.Data.Charge.MemberID) || strings.Contains(viewerUsage.Body.String(), `"reserved":405`) {
		t.Fatalf("viewer saw another member's usage: %d %s", viewerUsage.Code, viewerUsage.Body.String())
	}
	status := call("GET", "/api/team/generation/"+receipt.Data.Charge.ID, viewer, nil)
	if status.Code != http.StatusOK || !strings.Contains(status.Body.String(), `"taskStatus":"queued"`) || !strings.Contains(status.Body.String(), `"phase":"running"`) {
		t.Fatalf("status: %d %s", status.Code, status.Body.String())
	}
	if result := call("GET", "/api/team/generation/"+receipt.Data.Charge.ID, outsider, nil); result.Code != http.StatusNotFound {
		t.Fatalf("another team read a charge: %d %s", result.Code, result.Body.String())
	}
	currentCanvas := call("GET", "/api/team/canvases/canvas", editor, nil)
	var canvasView struct {
		Data struct {
			Revision int64 `json:"revision"`
		} `json:"data"`
	}
	if err := json.Unmarshal(currentCanvas.Body.Bytes(), &canvasView); err != nil || canvasView.Data.Revision < 1 {
		t.Fatalf("read generated canvas: %s %v", currentCanvas.Body.String(), err)
	}
	removed := call("PUT", "/api/team/canvases/canvas", editor, map[string]any{"revision": canvasView.Data.Revision, "document": map[string]any{"nodes": []any{}, "connections": []any{}}})
	if removed.Code != http.StatusConflict {
		t.Fatalf("pending node removed through API: %d %s", removed.Code, removed.Body.String())
	}
	recoverPath := "/api/team/generation/task/" + receipt.Data.Charge.TaskID + "/recover-delivery"
	for _, denied := range []struct {
		token string
		code  int
	}{{viewer, http.StatusForbidden}, {otherEditor, http.StatusForbidden}, {outsider, http.StatusNotFound}, {"", http.StatusUnauthorized}, {editor, http.StatusConflict}, {admin, http.StatusConflict}} {
		if result := call("POST", recoverPath, denied.token, nil); result.Code != denied.code {
			t.Fatalf("unsafe recovery: got %d want %d: %s", result.Code, denied.code, result.Body.String())
		}
	}
	originalPath := "/api/team/generation/task/" + receipt.Data.Charge.TaskID + "/recover-original"
	for _, denied := range []struct {
		token string
		code  int
	}{{viewer, http.StatusForbidden}, {otherEditor, http.StatusForbidden}, {outsider, http.StatusNotFound}, {"", http.StatusUnauthorized}, {editor, http.StatusConflict}, {admin, http.StatusConflict}} {
		if result := call("POST", originalPath, denied.token, nil); result.Code != denied.code {
			t.Fatalf("unsafe original recovery: got %d want %d: %s", result.Code, denied.code, result.Body.String())
		}
	}
	cancelPath := "/api/team/generation/task/" + receipt.Data.Charge.TaskID + "/cancel"
	if result := call("POST", cancelPath, viewer, nil); result.Code != http.StatusForbidden {
		t.Fatalf("viewer cancelled task: %d %s", result.Code, result.Body.String())
	}
	if result := call("POST", cancelPath, outsider, nil); result.Code != http.StatusNotFound {
		t.Fatalf("another team cancelled task: %d %s", result.Code, result.Body.String())
	}
	cancelled := call("POST", cancelPath, editor, nil)
	if cancelled.Code != http.StatusOK || !strings.Contains(cancelled.Body.String(), `"status":"refunded"`) {
		t.Fatalf("cancel queued task: %d %s", cancelled.Code, cancelled.Body.String())
	}
	if again := call("POST", cancelPath, editor, nil); again.Code != http.StatusOK {
		t.Fatalf("cancel replay: %d %s", again.Code, again.Body.String())
	}
	refundedUsage := call("GET", "/api/team/points/usage", editor, nil)
	if refundedUsage.Code != http.StatusOK || !strings.Contains(refundedUsage.Body.String(), `"refunded":405`) || !strings.Contains(refundedUsage.Body.String(), `"reserved":0`) {
		t.Fatalf("refund usage: %d %s", refundedUsage.Code, refundedUsage.Body.String())
	}
	balance, err := service.PointAccount(group.ID, owner)
	if err != nil || balance.Account.Balance != 500 {
		t.Fatalf("queued cancel refund: %+v %v", balance, err)
	}
	unrecoverable := "unrecoverable"
	for _, fixture := range []struct {
		task   model.Task
		charge model.TeamGenerationCharge
		phase  string
		retry  string
		reason string
	}{
		{model.Task{ID: "pending-result", UserID: group.ID, Type: "canvas_video", Status: model.TaskStatusFailed, Stage: "生成失败", Error: "401 unauthorized api_key=fixture-secret", ErrorCode: "auth", ProviderRequestID: "accepted-job", RouteRun: 1,
			FailureDiagnostics: &model.TaskFailureDiagnostics{Source: "upstream_http", HTTPStatus: 401, ProviderCode: "invalid_api_key", RequestID: "fixture-request-123", Summary: "Unauthorized api_key=fixture-secret", Input: &model.TaskDiagnosticInput{PromptChars: 5}}},
			model.TeamGenerationCharge{ID: "pending-charge", TeamID: group.ID, TaskID: "pending-result", Status: "settled", RouteRun: 1}, "retrievable", "blocked", "provider_result_pending"},
		{model.Task{ID: "unsent-result", UserID: group.ID, Type: "canvas_image", Status: model.TaskStatusFailed, Stage: "请求尚未提交", Error: "network error", RouteRun: 1}, model.TeamGenerationCharge{ID: "unsent-charge", TeamID: group.ID, TaskID: "unsent-result", Status: "refunded", RouteRun: 1}, "failed", "allowed", "request_not_sent_refunded"},
		{model.Task{ID: "transport-unsent", UserID: group.ID, Type: "canvas_video", Status: model.TaskStatusFailed, Stage: "任务失败", Error: "EOF", ErrorCode: "request_not_sent", RecoveryOutcome: &unrecoverable, RouteRun: 1}, model.TeamGenerationCharge{ID: "transport-charge", TeamID: group.ID, TaskID: "transport-unsent", Kind: "video", Status: "refunded", Points: 405, RouteRun: 1}, "failed", "confirm", "request_not_sent_refunded"},
		{model.Task{ID: "earlier-send", UserID: group.ID, Type: "canvas_video", Status: model.TaskStatusFailed, Stage: "任务失败", Error: "EOF", ErrorCode: "request_not_sent", RecoveryOutcome: &unrecoverable, RouteRun: 1}, model.TeamGenerationCharge{ID: "earlier-charge", TeamID: group.ID, TaskID: "earlier-send", Kind: "video", Status: "refunded", Points: 195, RouteRun: 1}, "failed", "confirm", "result_unrecoverable"},
		{model.Task{ID: "refund-unverified", UserID: group.ID, Type: "canvas_video", Status: model.TaskStatusFailed, Stage: "任务失败", Error: "EOF", ErrorCode: "request_not_sent", RecoveryOutcome: &unrecoverable, RouteRun: 1}, model.TeamGenerationCharge{ID: "unverified-charge", TeamID: group.ID, TaskID: "refund-unverified", Status: "refunded", RouteRun: 1}, "failed", "confirm", "result_unrecoverable"},
		{model.Task{ID: "charge-reserved", UserID: group.ID, Type: "canvas_video", Status: model.TaskStatusFailed, Stage: "submission_unknown", RouteRun: 1}, model.TeamGenerationCharge{ID: "reserved-charge", TeamID: group.ID, TaskID: "charge-reserved", Status: "reserved", RouteRun: 1}, "retrievable", "blocked", "provider_result_pending"},
		{model.Task{ID: "delivery-result", UserID: group.ID, Type: "canvas_video", Status: model.TaskStatusSucceeded, Stage: "delivery_timed_out", ResultJSON: `{"video":"resource:pending"}`, RouteRun: 1}, model.TeamGenerationCharge{ID: "delivery-charge", TeamID: group.ID, TaskID: "delivery-result", Status: "settled", RouteRun: 1}, "retrievable", "blocked", ""},
		{model.Task{ID: "missing-result", UserID: group.ID, Type: "canvas_video", Status: model.TaskStatusSucceeded, RouteRun: 1}, model.TeamGenerationCharge{ID: "missing-charge", TeamID: group.ID, TaskID: "missing-result", Status: "settled", RouteRun: 1}, "retrievable", "blocked", ""},
		{model.Task{ID: "new-route", UserID: group.ID, Type: "canvas_video", Status: model.TaskStatusFailed, Stage: "请求尚未提交", Error: "network error", RouteRun: 2}, model.TeamGenerationCharge{ID: "old-route-charge", TeamID: group.ID, TaskID: "new-route", Status: "refunded", RouteRun: 1}, "retrievable", "blocked", "evidence_unavailable"},
	} {
		fixture.charge.MemberID, fixture.charge.OperationID, fixture.charge.RequestHash = receipt.Data.Charge.MemberID, "op-"+fixture.charge.ID, "fixture"
		fixture.charge.CanvasID, fixture.charge.NodeID = "canvas", "node"
		switch fixture.task.ID {
		case "transport-unsent", "earlier-send", "refund-unverified", "new-route":
			fixture.task.ProjectID = "refund-canvas"
			fixture.charge.CanvasID, fixture.charge.NodeID = fixture.task.ProjectID, fixture.task.ID
		}
		if err := db.Create(&fixture.task).Error; err != nil {
			t.Fatal(err)
		}
		if err := db.Create(&fixture.charge).Error; err != nil {
			t.Fatal(err)
		}
		if fixture.task.ID == "transport-unsent" || fixture.task.ID == "earlier-send" {
			attempt := model.RouteAttempt{ID: fixture.task.ID + "-unsent", TaskID: fixture.task.ID, RouteRun: 1, AttemptNumber: 2, DispatchState: "submission_unknown"}
			if err := db.Create(&attempt).Error; err != nil {
				t.Fatal(err)
			}
			if err := db.Create(&model.ImageSubmission{AttemptID: attempt.ID, TaskID: fixture.task.ID, UserID: group.ID, SendCount: 1, TeamSendState: model.TeamSendNotSent}).Error; err != nil {
				t.Fatal(err)
			}
			if fixture.task.ID == "earlier-send" {
				if err := db.Create(&model.RouteAttempt{ID: "earlier-accepted", TaskID: fixture.task.ID, RouteRun: 1, AttemptNumber: 1, DispatchState: "accepted"}).Error; err != nil {
					t.Fatal(err)
				}
			}
		}
		for _, path := range []string{"/api/team/generation/" + fixture.charge.ID, "/api/team/generation/task/" + fixture.task.ID} {
			response := call("GET", path, viewer, nil)
			var decoded struct {
				Data team.GenerationStatus `json:"data"`
			}
			if err := json.Unmarshal(response.Body.Bytes(), &decoded); err != nil || response.Code != http.StatusOK || decoded.Data.Outcome == nil || decoded.Data.Outcome.Phase != fixture.phase || decoded.Data.Outcome.Regenerate != fixture.retry {
				t.Fatalf("task outcome %s: %d %s %v", path, response.Code, response.Body.String(), err)
			}
			if (fixture.reason != "" && decoded.Data.Outcome.Reason != fixture.reason) || decoded.Data.Charge.Status != fixture.charge.Status {
				t.Fatalf("task reason or points status %s: %s", path, response.Body.String())
			}
			if strings.Contains(response.Body.String(), "fixture-secret") || strings.Contains(response.Body.String(), "apiCost") {
				t.Fatalf("private task data in member response: %s", response.Body.String())
			}
			if fixture.task.ID == "pending-result" {
				if !strings.Contains(decoded.Data.Error, "鉴权") || decoded.Data.FailureDiagnostics != nil || decoded.Data.ErrorCode != "" {
					t.Fatalf("viewer received invalid task failure projection: %s", response.Body.String())
				}
				for _, reader := range []string{editor, admin} {
					detailed := call("GET", path, reader, nil)
					var result struct {
						Data team.GenerationStatus `json:"data"`
					}
					if err := json.Unmarshal(detailed.Body.Bytes(), &result); err != nil || detailed.Code != http.StatusOK || result.Data.ErrorCode != "auth" {
						t.Fatalf("task diagnostics not available: %d %s %v", detailed.Code, detailed.Body.String(), err)
					}
					evidence := result.Data.FailureDiagnostics
					if evidence == nil || evidence.Source != "upstream_http" || evidence.HTTPStatus != 401 || evidence.RequestID != "fixture-request-123" || evidence.Input != nil || strings.Contains(detailed.Body.String(), "fixture-secret") {
						t.Fatalf("task diagnostics missing or not sanitized: %s", detailed.Body.String())
					}
				}
			}
			if foreign := call("GET", path, outsider, nil); foreign.Code != http.StatusNotFound {
				t.Fatalf("foreign team read task outcome: %d %s", foreign.Code, foreign.Body.String())
			}
		}
	}
	t.Run("refund projection keeps a historical canvas stable for quotes", func(t *testing.T) {
		initial, err := workspace.CreateCanvas(editor, json.RawMessage(`{
			"id":"refund-canvas","revision":0,"title":"历史失败","connections":[],
			"nodes":[
				{"id":"transport-unsent","type":"video","metadata":{
					"model":"test::video","prompt":"scene","seconds":"15","vquality":"720p","generateAudio":false,
					"taskId":"transport-unsent","status":"error",
					"taskOutcome":{"phase":"failed","regenerate":"confirm","reason":"result_unrecoverable"}
				}},
				{"id":"earlier-send","type":"video","metadata":{"taskId":"earlier-send","status":"error"}},
				{"id":"refund-unverified","type":"video","metadata":{"taskId":"refund-unverified","status":"error"}},
				{"id":"new-route","type":"video","metadata":{"taskId":"new-route","status":"error"}}
			]
		}`))
		if err != nil {
			t.Fatal(err)
		}
		if err := appService.RecoverIncompleteGenerationDeliveries(0); err != nil {
			t.Fatal(err)
		}
		canvas := call("GET", "/api/team/canvases/refund-canvas", viewer, nil)
		var saved struct {
			Data struct {
				Revision int64 `json:"revision"`
				Nodes    []struct {
					ID       string `json:"id"`
					Metadata struct {
						TaskOutcome *model.TaskOutcome `json:"taskOutcome"`
					} `json:"metadata"`
				} `json:"nodes"`
			} `json:"data"`
		}
		if err := json.Unmarshal(canvas.Body.Bytes(), &saved); err != nil || canvas.Code != http.StatusOK || saved.Data.Revision <= initial.Revision || len(saved.Data.Nodes) != 4 {
			t.Fatalf("failure projection did not update the historical canvas: %d %s %v", canvas.Code, canvas.Body.String(), err)
		}
		for _, node := range saved.Data.Nodes {
			outcome := node.Metadata.TaskOutcome
			confirmed := node.ID == "transport-unsent"
			if outcome == nil || (outcome.Reason == "request_not_sent_refunded") != confirmed || (confirmed && outcome.Regenerate != "confirm") {
				t.Fatalf("unexpected proof or retry outcome on node %s: %+v", node.ID, outcome)
			}
		}
		for range 2 {
			if err := appService.RecoverIncompleteGenerationDeliveries(0); err != nil {
				t.Fatal(err)
			}
			response := call("POST", "/api/team/generation/quote", editor, map[string]string{"canvasId": "refund-canvas", "nodeId": "transport-unsent"})
			var quote struct {
				Data team.GenerationQuote `json:"data"`
			}
			if err := json.Unmarshal(response.Body.Bytes(), &quote); err != nil || response.Code != http.StatusOK || quote.Data.CanvasRevision != saved.Data.Revision || quote.Data.Pricing.Points != 405 {
				t.Fatalf("free quote or revision changed after background recovery: %d %s %v", response.Code, response.Body.String(), err)
			}
		}
		account, err := service.PointAccount(group.ID, owner)
		if err != nil || account.Account.Balance != balance.Account.Balance {
			t.Fatalf("free quotes changed points: %+v %v", account, err)
		}
	})
	png, err := base64.StdEncoding.DecodeString("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/a90AAAAASUVORK5CYII=")
	if err != nil {
		t.Fatal(err)
	}
	resource, err := appService.UploadLocalResourceFile(group.ID, "recovery.png", int64(len(png)), "image", 1, 1, 0, bytes.NewReader(png))
	if err != nil {
		t.Fatal(err)
	}
	output, err := json.Marshal(map[string]any{"images": []any{map[string]string{"resourceId": resource.ID}}})
	if err != nil {
		t.Fatal(err)
	}
	recoveryTask := model.Task{ID: "http-recovery", UserID: group.ID, ProjectID: "canvas", Type: "canvas_image", Status: model.TaskStatusSucceeded, Stage: "delivery_timed_out", ResultJSON: string(output), RouteRun: 1}
	recoveryCharge := model.TeamGenerationCharge{ID: "http-recovery-charge", TeamID: group.ID, MemberID: receipt.Data.Charge.MemberID, OperationID: "http-recovery-op", RequestHash: "fixture", CanvasID: "canvas", NodeID: "node", TaskID: recoveryTask.ID, Status: "settled", RouteRun: 1}
	if err := db.Create(&recoveryTask).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&recoveryCharge).Error; err != nil {
		t.Fatal(err)
	}
	recoveryURL := "/api/team/generation/task/" + recoveryTask.ID + "/recover-delivery"
	for _, denied := range []struct {
		token string
		code  int
	}{{viewer, http.StatusForbidden}, {otherEditor, http.StatusForbidden}, {outsider, http.StatusNotFound}} {
		if response := call("POST", recoveryURL, denied.token, nil); response.Code != denied.code {
			t.Fatalf("unauthorized delivery recovery: %d %s", response.Code, response.Body.String())
		}
	}
	for _, identity := range []string{admin, editor} {
		response := call("POST", recoveryURL, identity, nil)
		if response.Code != http.StatusOK || !strings.Contains(response.Body.String(), `"phase":"ready"`) || strings.Contains(response.Body.String(), "apiCost") {
			t.Fatalf("recover original output: %d %s", response.Code, response.Body.String())
		}
	}
	balance, err = service.PointAccount(group.ID, owner)
	if err != nil || balance.Account.Balance != 500 {
		t.Fatalf("delivery recovery changed points: %+v %v", balance.Account, err)
	}
	var creates int64
	if err := db.Model(&model.ApiCallLog{}).Where("request_kind = ?", "create").Count(&creates).Error; err != nil || creates != 0 {
		t.Fatalf("delivery recovery called an upstream generator: %d %v", creates, err)
	}
	for _, response := range []*httptest.ResponseRecorder{result, limited, submitted, replayed, status, cancelled, usage, viewerUsage, refundedUsage} {
		for _, forbidden := range []string{"apiCost", "550000", "8250000", "0.55", "test-only"} {
			if strings.Contains(response.Body.String(), forbidden) {
				t.Fatalf("private data in member response: %s", response.Body.String())
			}
		}
	}
}
