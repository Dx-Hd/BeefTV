package handler

import (
	"bytes"
	"encoding/binary"
	"encoding/json"
	"image"
	"image/png"
	"mime/multipart"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/gin-gonic/gin"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/database"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/project"
	"infinite-canvas/backend/internal/repository"
	"infinite-canvas/backend/internal/team"
)

func TestTeamCanvasCharacterHTTPWithUploadedMedia(t *testing.T) {
	gin.SetMode(gin.TestMode)
	dir := t.TempDir()
	db, err := database.Open(database.Config{Driver: "sqlite", DSN: filepath.Join(dir, "characters.db")})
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
	members := team.New(db)
	first, err := members.Create("owner", "team one")
	if err != nil {
		t.Fatal(err)
	}
	second, err := members.Create("owner", "team two")
	if err != nil {
		t.Fatal(err)
	}
	join := func(teamID, login, role string) string {
		t.Helper()
		_, invite, err := members.Invite(teamID, team.Principal{WorkspaceID: "owner"}, role, time.Now().Add(time.Hour))
		if err != nil {
			t.Fatal(err)
		}
		_, token, err := members.Join(invite, login, login, "a-secure-passphrase")
		if err != nil {
			t.Fatal(err)
		}
		return token
	}
	editor := join(first.ID, "character-editor", team.RoleEditor)
	viewer := join(first.ID, "character-viewer", team.RoleViewer)
	outsider := join(second.ID, "character-outsider", team.RoleEditor)
	appService := app.NewLocal(repository.New(db), dir)
	t.Cleanup(func() { _ = appService.Close() })
	workspace := team.NewCanvasWorkspace(db, appService.CanvasService(), appService.ResourceService(), appService)
	projects := project.New(repository.New(db), project.Dependencies{})
	linked, err := projects.CreateProject(first.ID, project.CreateProjectRequest{Name: "角色项目"})
	if err != nil {
		t.Fatal(err)
	}
	if _, err := workspace.CreateCanvas(editor, json.RawMessage(`{"id":"character-http-canvas","revision":0,"title":"画布","nodes":[],"connections":[]}`)); err != nil {
		t.Fatal(err)
	}
	if _, err := workspace.AssignCanvasProject(editor, "character-http-canvas", linked.ID, 1); err != nil {
		t.Fatal(err)
	}
	router := TeamMemberHandler(members, nil, workspace, nil, nil, "owner")
	call := func(method, path, token string, body any) *httptest.ResponseRecorder {
		t.Helper()
		var payload []byte
		if body != nil {
			payload, err = json.Marshal(body)
			if err != nil {
				t.Fatal(err)
			}
		}
		req := httptest.NewRequest(method, path, bytes.NewReader(payload))
		req.Header.Set("Content-Type", "application/json")
		if token != "" {
			req.Header.Set("Authorization", "Bearer "+token)
		}
		out := httptest.NewRecorder()
		router.ServeHTTP(out, req)
		return out
	}
	require := func(response *httptest.ResponseRecorder, status int) {
		t.Helper()
		if response.Code != status {
			t.Fatalf("status=%d want=%d body=%s", response.Code, status, response.Body.String())
		}
	}
	upload := func(token, kind, filename string, data []byte) string {
		t.Helper()
		var body bytes.Buffer
		form := multipart.NewWriter(&body)
		file, err := form.CreateFormFile("file", filename)
		if err != nil {
			t.Fatal(err)
		}
		if _, err := file.Write(data); err != nil {
			t.Fatal(err)
		}
		if err := form.WriteField("kind", kind); err != nil {
			t.Fatal(err)
		}
		if err := form.Close(); err != nil {
			t.Fatal(err)
		}
		req := httptest.NewRequest(http.MethodPost, "/api/team/resources", &body)
		req.Header.Set("Authorization", "Bearer "+token)
		req.Header.Set("Content-Type", form.FormDataContentType())
		req.Header.Set("X-Idempotency-Key", kind+"-character-fixture")
		response := httptest.NewRecorder()
		router.ServeHTTP(response, req)
		require(response, http.StatusOK)
		var envelope struct {
			Data team.MediaView `json:"data"`
		}
		if err := json.Unmarshal(response.Body.Bytes(), &envelope); err != nil || envelope.Data.ID == "" {
			t.Fatalf("upload: %s %v", response.Body.String(), err)
		}
		return envelope.Data.ID
	}
	var imageBytes bytes.Buffer
	if err := png.Encode(&imageBytes, image.NewRGBA(image.Rect(0, 0, 2, 2))); err != nil {
		t.Fatal(err)
	}
	imageID := upload(editor, "image", "image.png", imageBytes.Bytes())
	foreignImageID := upload(outsider, "image", "image.png", imageBytes.Bytes())
	wav := make([]byte, 44+160)
	copy(wav[0:], "RIFF")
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
	binary.LittleEndian.PutUint32(wav[40:], 160)
	audioID := upload(editor, "audio", "voice.wav", wav)
	base := "/api/team/projects/" + linked.ID
	query := "?canvasId=character-http-canvas"
	create := map[string]any{"canvasId": "character-http-canvas", "name": "角色甲", "definition": map[string]any{"role": "主角", "aliases": []string{"小甲"}, "apiKey": "private-secret"}}
	require(call(http.MethodPost, base+"/characters", viewer, create), http.StatusForbidden)
	require(call(http.MethodPost, base+"/characters", outsider, create), http.StatusNotFound)
	require(call(http.MethodGet, base+"/characters"+query, "", nil), http.StatusUnauthorized)
	response := call(http.MethodPost, base+"/characters", editor, create)
	require(response, http.StatusOK)
	var envelope struct {
		Data project.CharacterDetail `json:"data"`
	}
	if err := json.Unmarshal(response.Body.Bytes(), &envelope); err != nil || envelope.Data.Asset.ID == "" {
		t.Fatalf("create character: %s %v", response.Body.String(), err)
	}
	if strings.Contains(response.Body.String(), "private-secret") || strings.Contains(response.Body.String(), "/api/resources/") {
		t.Fatal("private fields leaked")
	}
	assetID, firstVersion := envelope.Data.Asset.ID, envelope.Data.Character.VersionID
	path := base + "/characters/" + assetID
	require(call(http.MethodGet, path+query, viewer, nil), http.StatusOK)
	require(call(http.MethodGet, path+query, outsider, nil), http.StatusNotFound)
	reps := map[string]any{"canvasId": "character-http-canvas", "versionId": firstVersion, "representations": []any{map[string]any{"role": "primary", "resourceId": foreignImageID}}}
	require(call(http.MethodPut, path+"/representations", editor, reps), http.StatusBadRequest)
	reps["representations"] = []any{map[string]any{"role": "primary", "resourceId": imageID}}
	response = call(http.MethodPut, path+"/representations", editor, reps)
	require(response, http.StatusOK)
	if err := json.Unmarshal(response.Body.Bytes(), &envelope); err != nil || len(envelope.Data.Character.Representations) != 1 {
		t.Fatalf("representations: %s %v", response.Body.String(), err)
	}
	imageVersion := envelope.Data.Character.VersionID
	stale := map[string]any{"canvasId": "character-http-canvas", "versionId": firstVersion, "name": "stale", "definition": map[string]any{}}
	require(call(http.MethodPatch, path, editor, stale), http.StatusConflict)
	voiceList := call(http.MethodGet, base+"/voice-profiles"+query, viewer, nil)
	require(voiceList, http.StatusOK)
	if !strings.Contains(voiceList.Body.String(), "builtin:alloy") {
		t.Fatalf("builtin voice absent: %s", voiceList.Body.String())
	}
	builtin := map[string]any{"canvasId": "character-http-canvas", "versionId": imageVersion, "voiceProfileId": "builtin:alloy"}
	response = call(http.MethodPut, path+"/voice", editor, builtin)
	require(response, http.StatusOK)
	if err := json.Unmarshal(response.Body.Bytes(), &envelope); err != nil || envelope.Data.Character.Voice == nil || envelope.Data.Character.Voice.Profile.VoiceKey != "alloy" || strings.HasPrefix(envelope.Data.Character.Voice.Profile.ID, "builtin:") {
		t.Fatalf("builtin voice: %s %v", response.Body.String(), err)
	}
	bind := map[string]any{"canvasId": "character-http-canvas", "versionId": envelope.Data.Character.VersionID, "sampleResourceId": audioID}
	response = call(http.MethodPut, path+"/voice", editor, bind)
	require(response, http.StatusOK)
	if err := json.Unmarshal(response.Body.Bytes(), &envelope); err != nil || envelope.Data.Character.Voice == nil || envelope.Data.Character.Voice.Profile.SampleResourceID != audioID {
		t.Fatalf("voice: %s %v", response.Body.String(), err)
	}
	voiceVersion := envelope.Data.Character.VersionID
	require(call(http.MethodDelete, path+"/voice"+query+"&versionId="+voiceVersion, viewer, nil), http.StatusForbidden)
	response = call(http.MethodDelete, path+"/voice"+query+"&versionId="+voiceVersion, editor, nil)
	require(response, http.StatusOK)
	envelope.Data = project.CharacterDetail{}
	if err := json.Unmarshal(response.Body.Bytes(), &envelope); err != nil || envelope.Data.Character.Voice != nil {
		t.Fatalf("unbind: %s %v", response.Body.String(), err)
	}
	response = call(http.MethodGet, path+query+"&versionId="+voiceVersion, viewer, nil)
	require(response, http.StatusOK)
	if err := json.Unmarshal(response.Body.Bytes(), &envelope); err != nil || envelope.Data.Character.Voice == nil {
		t.Fatalf("pinned voice: %s %v", response.Body.String(), err)
	}
	response = call(http.MethodGet, base+"/characters"+query, viewer, nil)
	require(response, http.StatusOK)
	if !strings.Contains(response.Body.String(), assetID) || strings.Contains(response.Body.String(), foreignImageID) || strings.Contains(response.Body.String(), "private-secret") {
		t.Fatalf("invalid list: %s", response.Body.String())
	}
	file := call(http.MethodGet, "/api/team/resources/"+imageID+"/file", viewer, nil)
	require(file, http.StatusOK)
	if !bytes.Equal(file.Body.Bytes(), imageBytes.Bytes()) {
		t.Fatal("uploaded representation bytes changed")
	}
}
