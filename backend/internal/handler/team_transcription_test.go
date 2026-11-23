package handler

import (
	"bytes"
	"context"
	"encoding/binary"
	"encoding/json"
	"io"
	"mime/multipart"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/database"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/repository"
	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
	"gorm.io/gorm"
)

type transcriptionHTTPFixture struct {
	db           *gorm.DB
	members      *team.Service
	workspace    *team.CanvasWorkspace
	app          *app.Service
	server       *httptest.Server
	teamID       string
	otherTeamID  string
	owner        team.Principal
	editor       model.TeamMember
	editorToken  string
	otherToken   string
	viewerToken  string
	foreignToken string
	resourceID   string
}

func transcriptionTestWAV() []byte {
	wav := make([]byte, 44+16000)
	copy(wav, "RIFF")
	binary.LittleEndian.PutUint32(wav[4:], uint32(len(wav)-8))
	copy(wav[8:], "WAVEfmt ")
	binary.LittleEndian.PutUint32(wav[16:], 16)
	binary.LittleEndian.PutUint16(wav[20:], 1)
	binary.LittleEndian.PutUint16(wav[22:], 1)
	binary.LittleEndian.PutUint32(wav[24:], 8000)
	binary.LittleEndian.PutUint32(wav[28:], 16000)
	binary.LittleEndian.PutUint16(wav[32:], 2)
	binary.LittleEndian.PutUint16(wav[34:], 16)
	copy(wav[36:], "data")
	binary.LittleEndian.PutUint32(wav[40:], 16000)
	return wav
}

func transcriptionTestFFmpeg(t *testing.T) string {
	t.Helper()
	if path, err := exec.LookPath("ffmpeg"); err == nil {
		return path
	}
	dir := t.TempDir()
	source := filepath.Join(dir, "fake_ffmpeg.go")
	program := `package main
import("io";"os")
func main(){if len(os.Args)<6{os.Exit(2)}; in,e:=os.Open(os.Args[4]);if e!=nil{os.Exit(3)};defer in.Close();out,e:=os.Create(os.Args[len(os.Args)-1]);if e!=nil{os.Exit(4)};defer out.Close();if _,e=io.Copy(out,in);e!=nil{os.Exit(5)}}`
	if err := os.WriteFile(source, []byte(program), 0600); err != nil {
		t.Fatal(err)
	}
	name := "fake-ffmpeg"
	goName := "go"
	if runtime.GOOS == "windows" {
		name += ".exe"
		goName += ".exe"
	}
	binaryPath := filepath.Join(dir, name)
	cmd := exec.Command(filepath.Join(runtime.GOROOT(), "bin", goName), "build", "-o", binaryPath, source)
	cmd.Env = append(os.Environ(), "GOTOOLCHAIN=local", "CGO_ENABLED=0")
	if output, err := cmd.CombinedOutput(); err != nil {
		t.Fatalf("build isolated ffmpeg fixture: %v %s", err, output)
	}
	return binaryPath
}

func newTranscriptionHTTPFixture(t *testing.T) *transcriptionHTTPFixture {
	t.Helper()
	gin.SetMode(gin.TestMode)
	dir := t.TempDir()
	db, err := database.Open(database.Config{Driver: "sqlite", DSN: filepath.Join(dir, "test.db")})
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
	if err := db.Create(&model.Workspace{ID: "fixture-owner", Name: "fixture"}).Error; err != nil {
		t.Fatal(err)
	}
	members := team.New(db)
	owner := team.Principal{WorkspaceID: "fixture-owner"}
	group, err := members.Create("fixture-owner", "fixture team")
	if err != nil {
		t.Fatal(err)
	}
	other, err := members.Create("fixture-owner", "other team")
	if err != nil {
		t.Fatal(err)
	}
	join := func(teamID, name, role string) (model.TeamMember, string) {
		t.Helper()
		_, invite, err := members.Invite(teamID, owner, role, time.Now().Add(time.Hour))
		if err != nil {
			t.Fatal(err)
		}
		member, token, err := members.Join(invite, name, name, "fixture-password")
		if err != nil {
			t.Fatal(err)
		}
		return member, token
	}
	editor, editorToken := join(group.ID, "fixture-editor", team.RoleEditor)
	_, otherToken := join(group.ID, "other-editor", team.RoleEditor)
	_, viewerToken := join(group.ID, "fixture-viewer", team.RoleViewer)
	_, foreignToken := join(other.ID, "foreign-editor", team.RoleEditor)
	service := app.NewLocal(repository.New(db), dir)
	t.Cleanup(func() { _ = service.Close() })
	workspace := team.NewCanvasWorkspace(db, service.CanvasService(), service.ResourceService(), service)
	server := httptest.NewServer(TeamMemberHandler(members, points.New(db), workspace, nil, nil, "fixture-owner"))
	t.Cleanup(server.Close)
	f := &transcriptionHTTPFixture{db: db, members: members, workspace: workspace, app: service, server: server, teamID: group.ID, otherTeamID: other.ID, owner: owner, editor: editor, editorToken: editorToken, otherToken: otherToken, viewerToken: viewerToken, foreignToken: foreignToken}
	var body bytes.Buffer
	form := multipart.NewWriter(&body)
	file, err := form.CreateFormFile("file", "fixture.wav")
	if err != nil {
		t.Fatal(err)
	}
	_, _ = file.Write(transcriptionTestWAV())
	_ = form.WriteField("kind", "audio")
	_ = form.Close()
	req, _ := http.NewRequest(http.MethodPost, server.URL+"/api/team/resources", &body)
	req.Header.Set("Authorization", "Bearer "+editorToken)
	req.Header.Set("Content-Type", form.FormDataContentType())
	req.Header.Set("X-Idempotency-Key", "fixture-audio-upload")
	response, err := http.DefaultClient.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	defer response.Body.Close()
	var uploaded struct {
		Data team.MediaView `json:"data"`
	}
	if response.StatusCode != http.StatusOK || json.NewDecoder(response.Body).Decode(&uploaded) != nil || uploaded.Data.ID == "" {
		t.Fatalf("upload fixture: %d", response.StatusCode)
	}
	f.resourceID = uploaded.Data.ID
	asset, _ := json.Marshal(map[string]any{"id": "fixture-audio-asset", "kind": "audio", "title": "fixture", "coverUrl": "", "tags": []string{}, "data": map[string]any{"storageKey": "resource:" + f.resourceID, "url": "/api/team/resources/" + f.resourceID + "/file", "mimeType": uploaded.Data.MimeType, "bytes": len(transcriptionTestWAV()), "durationMs": 1000}})
	if _, err := workspace.CreateAsset(editorToken, asset); err != nil {
		t.Fatal(err)
	}
	return f
}

func (f *transcriptionHTTPFixture) createCanvas(t *testing.T, id, node string) {
	t.Helper()
	data, _ := json.Marshal(map[string]any{"id": id, "revision": 0, "title": "fixture", "nodes": []any{map[string]any{"id": node, "type": "audio", "metadata": map[string]any{"storageKey": "resource:" + f.resourceID, "assetId": "fixture-audio-asset"}}}, "connections": []any{}})
	if _, err := f.workspace.CreateCanvas(f.editorToken, data); err != nil {
		t.Fatal(err)
	}
}

func (f *transcriptionHTTPFixture) call(t *testing.T, method, path, token string, payload any) (int, []byte) {
	t.Helper()
	var body io.Reader
	if payload != nil {
		encoded, err := json.Marshal(payload)
		if err != nil {
			t.Fatal(err)
		}
		body = bytes.NewReader(encoded)
	}
	req, err := http.NewRequest(method, f.server.URL+path, body)
	if err != nil {
		t.Fatal(err)
	}
	if token != "" {
		req.Header.Set("Authorization", "Bearer "+token)
	}
	if payload != nil {
		req.Header.Set("Content-Type", "application/json")
	}
	response, err := http.DefaultClient.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	defer response.Body.Close()
	result, err := io.ReadAll(response.Body)
	if err != nil {
		t.Fatal(err)
	}
	return response.StatusCode, result
}

func transcriptionHTTPView(t *testing.T, status int, body []byte) team.TeamTranscriptionView {
	t.Helper()
	var envelope struct {
		Data team.TeamTranscriptionView `json:"data"`
	}
	if status != http.StatusOK || json.Unmarshal(body, &envelope) != nil || envelope.Data.TaskID == "" {
		t.Fatalf("transcription response: %d %s", status, body)
	}
	return envelope.Data
}

func TestTeamTranscriptionHTTPWorkerAndRecovery(t *testing.T) {
	var calls atomic.Int32
	whisper := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		calls.Add(1)
		if r.Method != http.MethodPost || r.URL.Path != "/inference" || r.Header.Get("Authorization") != "" {
			t.Errorf("unexpected whisper request: %s %s", r.Method, r.URL.Path)
			http.Error(w, "unexpected", http.StatusBadRequest)
			return
		}
		if err := r.ParseMultipartForm(4 << 20); err != nil || r.FormValue("model") != "" {
			t.Errorf("invalid whisper request: %v", err)
			http.Error(w, "invalid", http.StatusBadRequest)
			return
		}
		file, _, err := r.FormFile("file")
		if err != nil {
			t.Error(err)
			http.Error(w, "missing", http.StatusBadRequest)
			return
		}
		defer file.Close()
		data, _ := io.ReadAll(file)
		if len(data) < 44 {
			t.Error("missing temporary audio")
		}
		w.Header().Set("Content-Type", "application/json")
		_, _ = io.WriteString(w, `{"language":"zh","segments":[{"start":0.1,"end":0.9,"text":"测试字幕"}]}`)
	}))
	defer whisper.Close()
	t.Setenv("CANVAS_WHISPER_BASE_URL", whisper.URL)
	t.Setenv("CANVAS_FFMPEG_PATH", transcriptionTestFFmpeg(t))
	f := newTranscriptionHTTPFixture(t)
	f.createCanvas(t, "canvas-main", "node-main")
	f.createCanvas(t, "canvas-stale", "node-stale")
	f.createCanvas(t, "canvas-revoked", "node-revoked")
	create := func(canvas, node, operation string) team.TeamTranscriptionRequest {
		return team.TeamTranscriptionRequest{OperationID: operation, CanvasID: canvas, CanvasRevision: 1, NodeID: node, ResourceID: f.resourceID}
	}
	post := func(token string, req team.TeamTranscriptionRequest) (int, []byte) {
		return f.call(t, "POST", "/api/team/canvases/"+req.CanvasID+"/transcriptions", token, req)
	}
	get := func(token, canvas, operation string) (int, []byte) {
		return f.call(t, "GET", "/api/team/canvases/"+canvas+"/transcriptions/"+operation, token, nil)
	}
	original := create("canvas-main", "node-main", "stable-operation")
	if status, _ := post(f.viewerToken, original); status != http.StatusForbidden {
		t.Fatalf("viewer create = %d", status)
	}
	if status, _ := post(f.foreignToken, original); status == http.StatusOK {
		t.Fatal("foreign team created task")
	}
	cloud := original
	cloud.Model = "not-allowed"
	if status, _ := post(f.editorToken, cloud); status != http.StatusBadRequest {
		t.Fatalf("cloud model accepted: %d", status)
	}
	badNode := original
	badNode.NodeID = "unrelated"
	if status, _ := post(f.editorToken, badNode); status != http.StatusConflict {
		t.Fatalf("unrelated node: %d", status)
	}
	t.Setenv("CANVAS_WHISPER_BASE_URL", "")
	if status, body := post(f.editorToken, original); status != http.StatusBadRequest || !strings.Contains(string(body), "未配置本地转写服务") {
		t.Fatalf("missing configuration: %d %s", status, body)
	}
	t.Setenv("CANVAS_WHISPER_BASE_URL", whisper.URL)
	status, body := post(f.editorToken, original)
	first := transcriptionHTTPView(t, status, body)
	status, body = post(f.editorToken, original)
	replay := transcriptionHTTPView(t, status, body)
	if first.TaskID != replay.TaskID {
		t.Fatal("lost response replay created another task")
	}
	changed := original
	changed.NodeID = "other-node"
	if status, _ := post(f.editorToken, changed); status != http.StatusConflict {
		t.Fatalf("operation reuse accepted: %d", status)
	}
	changed = original
	changed.OperationID = "second-operation"
	if status, body := post(f.editorToken, changed); status != http.StatusConflict || !strings.Contains(string(body), "team_transcription_pending") || !strings.Contains(string(body), original.OperationID) {
		t.Fatalf("active task was not recovered: %d %s", status, body)
	}
	changed = original
	changed.CanvasID, changed.NodeID = "canvas-stale", "node-stale"
	if status, _ := post(f.editorToken, changed); status != http.StatusConflict {
		t.Fatalf("operation reused across canvases: %d", status)
	}
	if status, _ := get(f.otherToken, "canvas-main", original.OperationID); status != http.StatusNotFound {
		t.Fatalf("other member read task: %d", status)
	}
	if status, _ := get(f.foreignToken, "canvas-main", original.OperationID); status != http.StatusNotFound {
		t.Fatalf("foreign team read task: %d", status)
	}
	if status, _ := get(f.viewerToken, "canvas-main", original.OperationID); status != http.StatusForbidden {
		t.Fatalf("viewer read task: %d", status)
	}
	stale := create("canvas-stale", "node-stale", "stale-operation")
	status, body = post(f.editorToken, stale)
	staleTask := transcriptionHTTPView(t, status, body)
	if _, _, err := f.workspace.CommitCanvas(f.editorToken, "canvas-stale", 1, json.RawMessage(`{"title":"changed"}`)); err != nil {
		t.Fatal(err)
	}
	status, body = get(f.editorToken, stale.CanvasID, stale.OperationID)
	if result := transcriptionHTTPView(t, status, body); !result.Stale || result.Result != nil {
		t.Fatal("changed canvas did not fence result")
	}
	_, invite, err := f.members.Invite(f.teamID, f.owner, team.RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	revokedMember, revokedToken, err := f.members.Join(invite, "revoked-editor", "revoked", "fixture-password")
	if err != nil {
		t.Fatal(err)
	}
	revoked := create("canvas-revoked", "node-revoked", "revoked-operation")
	status, body = post(revokedToken, revoked)
	revokedTask := transcriptionHTTPView(t, status, body)
	inactive := false
	if err := f.members.UpdateMember(f.teamID, revokedMember.ID, f.owner, "", &inactive); err != nil {
		t.Fatal(err)
	}
	if status, _ := get(revokedToken, revoked.CanvasID, revoked.OperationID); status != http.StatusUnauthorized {
		t.Fatalf("revoked session read task: %d", status)
	}
	f.app.StartWorker()
	t.Cleanup(func() {
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		_ = f.app.StopWorker(ctx)
	})
	deadline := time.NewTimer(30 * time.Second)
	defer deadline.Stop()
	ticker := time.NewTicker(100 * time.Millisecond)
	defer ticker.Stop()
	for {
		status, body = get(f.editorToken, original.CanvasID, original.OperationID)
		view := transcriptionHTTPView(t, status, body)
		if view.Status == model.TaskStatusSucceeded {
			if view.Result == nil || len(view.Result.Segments) != 1 || view.Result.Segments[0].Text != "测试字幕" {
				t.Fatalf("unexpected result: %+v", view.Result)
			}
			break
		}
		if view.Status == model.TaskStatusFailed {
			t.Fatalf("local task failed: %+v", view)
		}
		select {
		case <-deadline.C:
			t.Fatalf("local task did not complete: %+v", view)
		case <-ticker.C:
		}
	}
	for _, id := range []string{staleTask.TaskID, revokedTask.TaskID} {
		for {
			var stored model.Task
			if err := f.db.Select("id", "status").First(&stored, "id = ?", id).Error; err != nil {
				t.Fatal(err)
			}
			if stored.Status == model.TaskStatusFailed {
				break
			}
			select {
			case <-deadline.C:
				t.Fatalf("fenced task did not fail: %s", id)
			case <-ticker.C:
			}
		}
	}
	if got := calls.Load(); got != 1 {
		t.Fatalf("fake whisper received %d requests, want 1", got)
	}
	var charges, events int64
	if err := f.db.Model(&model.TeamGenerationCharge{}).Count(&charges).Error; err != nil {
		t.Fatal(err)
	}
	if err := f.db.Model(&model.TeamPointEvent{}).Count(&events).Error; err != nil {
		t.Fatal(err)
	}
	if charges != 0 || events != 0 {
		t.Fatalf("local transcription created billing rows: %d %d", charges, events)
	}
	if err := f.db.Model(&model.Resource{}).Where("id = ?", f.resourceID).Update("status", model.ResourceStatusFailed).Error; err != nil {
		t.Fatal(err)
	}
	status, body = get(f.editorToken, original.CanvasID, original.OperationID)
	if view := transcriptionHTTPView(t, status, body); !view.Stale || view.Result != nil {
		t.Fatal("changed media exposed old result")
	}
	if err := f.members.UpdateMember(f.teamID, f.editor.ID, f.owner, "", &inactive); err != nil {
		t.Fatal(err)
	}
	if status, _ := get(f.editorToken, original.CanvasID, original.OperationID); status != http.StatusUnauthorized {
		t.Fatalf("revoked editor read task: %d", status)
	}
}
