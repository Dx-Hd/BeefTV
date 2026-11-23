package handler

import (
	"bytes"
	"encoding/binary"
	"encoding/json"
	"fmt"
	"image"
	"image/png"
	"mime/multipart"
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

func TestTeamMediaUploadAndOwnedDelivery(t *testing.T) {
	dir := t.TempDir()
	db, err := database.Open(database.Config{Driver: "sqlite", DSN: filepath.Join(dir, "team.db")})
	if err != nil {
		t.Fatal(err)
	}
	if err = database.ConfigurePool(db); err != nil {
		t.Fatal(err)
	}
	conn, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = conn.Close() })
	if err = database.MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	if err = db.Create(&model.Workspace{ID: "owner", Name: "owner"}).Error; err != nil {
		t.Fatal(err)
	}
	service := team.New(db)
	owner := team.Principal{WorkspaceID: "owner"}
	first, err := service.Create("owner", "first")
	if err != nil {
		t.Fatal(err)
	}
	second, err := service.Create("owner", "second")
	if err != nil {
		t.Fatal(err)
	}
	join := func(teamID, name, role string) (model.TeamMember, string) {
		t.Helper()
		_, invite, err := service.Invite(teamID, owner, role, time.Now().Add(time.Hour))
		if err != nil {
			t.Fatal(err)
		}
		member, token, err := service.Join(invite, name, name, "a-secure-passphrase")
		if err != nil {
			t.Fatal(err)
		}
		return member, token
	}
	editor, editorToken := join(first.ID, "editor", team.RoleEditor)
	_, viewerToken := join(first.ID, "viewer", team.RoleViewer)
	_, outsiderToken := join(second.ID, "outsider", team.RoleEditor)
	appService := app.NewLocal(repository.New(db), dir)
	t.Cleanup(func() { _ = appService.Close() })
	workspace := team.NewCanvasWorkspace(db, appService.CanvasService(), appService.ResourceService(), appService)
	router := TeamMemberHandler(service, points.New(db), workspace, nil, nil, "owner")
	call := func(req *http.Request, token string) *httptest.ResponseRecorder {
		t.Helper()
		if token != "" {
			req.Header.Set("Authorization", "Bearer "+token)
		}
		result := httptest.NewRecorder()
		router.ServeHTTP(result, req)
		return result
	}
	uploadSequence := 0
	upload := func(token, kind, name string, content []byte, operationIDs ...string) *httptest.ResponseRecorder {
		t.Helper()
		uploadSequence++
		operationID := fmt.Sprintf("upload-%d", uploadSequence)
		if len(operationIDs) > 0 {
			operationID = operationIDs[0]
		}
		var body bytes.Buffer
		form := multipart.NewWriter(&body)
		file, err := form.CreateFormFile("file", name)
		if err != nil {
			t.Fatal(err)
		}
		if _, err := file.Write(content); err != nil {
			t.Fatal(err)
		}
		if err := form.WriteField("kind", kind); err != nil {
			t.Fatal(err)
		}
		if err := form.Close(); err != nil {
			t.Fatal(err)
		}
		req := httptest.NewRequest(http.MethodPost, "/api/team/resources", &body)
		req.Header.Set("Content-Type", form.FormDataContentType())
		req.Header.Set("X-Idempotency-Key", operationID)
		return call(req, token)
	}
	var picture bytes.Buffer
	if err := png.Encode(&picture, image.NewRGBA(image.Rect(0, 0, 2, 2))); err != nil {
		t.Fatal(err)
	}
	if result := upload(viewerToken, "image", "image.png", picture.Bytes()); result.Code != http.StatusForbidden {
		t.Fatalf("viewer upload: %d %s", result.Code, result.Body.String())
	}
	if result := upload(editorToken, "image", "image.png", picture.Bytes(), ""); result.Code != http.StatusBadRequest {
		t.Fatalf("upload without identity: %d", result.Code)
	}
	result := upload(editorToken, "image", "image.png", picture.Bytes(), "stable-upload")
	if result.Code != http.StatusOK {
		t.Fatalf("editor upload: %d %s", result.Code, result.Body.String())
	}
	if strings.Contains(result.Body.String(), "objectKey") || strings.Contains(result.Body.String(), "userId") || strings.Contains(result.Body.String(), "bucket") {
		t.Fatal("storage information leaked")
	}
	var response struct {
		Data team.MediaView `json:"data"`
	}
	if err := json.Unmarshal(result.Body.Bytes(), &response); err != nil || response.Data.ID == "" {
		t.Fatalf("upload response: %v %s", err, result.Body.String())
	}
	id := response.Data.ID
	metadata := func(token string) *httptest.ResponseRecorder {
		return call(httptest.NewRequest(http.MethodGet, "/api/team/resources/"+id, nil), token)
	}
	if result := metadata(viewerToken); result.Code != http.StatusOK || json.Unmarshal(result.Body.Bytes(), &response) != nil || response.Data.ID != id || response.Data.Kind != "image" {
		t.Fatalf("team media metadata: %d %s", result.Code, result.Body.String())
	} else if strings.Contains(result.Body.String(), "objectKey") || strings.Contains(result.Body.String(), "userId") || strings.Contains(result.Body.String(), "bucket") {
		t.Fatal("storage information leaked in metadata")
	}
	if result := metadata(outsiderToken); result.Code != http.StatusNotFound {
		t.Fatalf("foreign team metadata: %d", result.Code)
	}
	if result := metadata(""); result.Code != http.StatusUnauthorized {
		t.Fatalf("anonymous metadata: %d", result.Code)
	}
	replayed := upload(editorToken, "image", "image.png", picture.Bytes(), "stable-upload")
	if replayed.Code != http.StatusOK || json.Unmarshal(replayed.Body.Bytes(), &response) != nil || response.Data.ID != id {
		t.Fatalf("upload replay created another resource: %d %s", replayed.Code, replayed.Body.String())
	}
	if result := upload(editorToken, "file", "other.txt", []byte("different"), "stable-upload"); result.Code != http.StatusConflict {
		t.Fatalf("reused upload identity with different file: %d %s", result.Code, result.Body.String())
	}
	foreignUpload := upload(outsiderToken, "image", "image.png", picture.Bytes(), "stable-upload")
	if foreignUpload.Code != http.StatusOK || json.Unmarshal(foreignUpload.Body.Bytes(), &response) != nil || response.Data.ID == id {
		t.Fatalf("upload identity crossed teams: %d %s", foreignUpload.Code, foreignUpload.Body.String())
	}
	get := func(token, rangeValue string) *httptest.ResponseRecorder {
		req := httptest.NewRequest(http.MethodGet, "/api/team/resources/"+id+"/file", nil)
		if rangeValue != "" {
			req.Header.Set("Range", rangeValue)
		}
		return call(req, token)
	}
	if result := get(viewerToken, ""); result.Code != http.StatusOK || !bytes.Equal(result.Body.Bytes(), picture.Bytes()) || result.Header().Get("Content-Type") != "image/png" {
		t.Fatalf("team download: %d %s", result.Code, result.Header().Get("Content-Type"))
	}
	if result := get(viewerToken, "bytes=0-7"); result.Code != http.StatusPartialContent || !bytes.Equal(result.Body.Bytes(), picture.Bytes()[:8]) || !strings.HasPrefix(result.Header().Get("Content-Range"), "bytes 0-7/") {
		t.Fatalf("range: %d %s", result.Code, result.Header().Get("Content-Range"))
	}
	if result := get(outsiderToken, ""); result.Code != http.StatusNotFound {
		t.Fatalf("foreign team download: %d", result.Code)
	}
	if result := get("", ""); result.Code != http.StatusUnauthorized {
		t.Fatalf("anonymous download: %d", result.Code)
	}
	asset := map[string]any{"document": map[string]any{"id": "image-asset", "kind": "image", "title": "图片", "coverUrl": "", "tags": []string{}, "data": map[string]any{"storageKey": "resource:" + id, "width": 2, "height": 2, "bytes": picture.Len(), "mimeType": "image/png"}}}
	body, _ := json.Marshal(asset)
	req := httptest.NewRequest(http.MethodPost, "/api/team/assets", bytes.NewReader(body))
	req.Header.Set("Content-Type", "application/json")
	if result := call(req, editorToken); result.Code != http.StatusOK {
		t.Fatalf("create image asset: %d %s", result.Code, result.Body.String())
	}
	asset["document"].(map[string]any)["id"] = "foreign-image-asset"
	foreignBody, _ := json.Marshal(asset)
	req = httptest.NewRequest(http.MethodPost, "/api/team/assets", bytes.NewReader(foreignBody))
	req.Header.Set("Content-Type", "application/json")
	if result := call(req, outsiderToken); result.Code == http.StatusOK {
		t.Fatal("foreign team created asset from another team's file")
	}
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
	result = upload(editorToken, "audio", "audio.wav", wav)
	if result.Code != http.StatusOK {
		t.Fatalf("upload audio: %d %s", result.Code, result.Body.String())
	}
	if err := json.Unmarshal(result.Body.Bytes(), &response); err != nil || response.Data.ID == "" {
		t.Fatalf("audio upload response: %v %s", err, result.Body.String())
	}
	audioID := response.Data.ID
	audioFile := call(httptest.NewRequest(http.MethodGet, "/api/team/resources/"+audioID+"/file", nil), viewerToken)
	if audioFile.Code != http.StatusOK || audioFile.Header().Get("Content-Type") != "audio/wav" || !bytes.Equal(audioFile.Body.Bytes(), wav) {
		t.Fatalf("audio delivery: %d %s", audioFile.Code, audioFile.Header().Get("Content-Type"))
	}
	if result := call(httptest.NewRequest(http.MethodGet, "/api/team/resources/"+audioID+"/file", nil), outsiderToken); result.Code != http.StatusNotFound {
		t.Fatalf("foreign team audio: %d", result.Code)
	}
	audioAsset := map[string]any{"document": map[string]any{"id": "audio-asset", "kind": "audio", "title": "音频", "coverUrl": "", "tags": []string{}, "data": map[string]any{"storageKey": "resource:" + audioID, "bytes": len(wav), "mimeType": response.Data.MimeType}}}
	body, _ = json.Marshal(audioAsset)
	req = httptest.NewRequest(http.MethodPost, "/api/team/assets", bytes.NewReader(body))
	req.Header.Set("Content-Type", "application/json")
	if result := call(req, editorToken); result.Code != http.StatusOK {
		t.Fatalf("create audio asset: %d %s", result.Code, result.Body.String())
	}
	canvas := map[string]any{"document": map[string]any{"id": "audio-canvas", "revision": 0, "title": "音频画布", "nodes": []any{}, "connections": []any{}}}
	body, _ = json.Marshal(canvas)
	req = httptest.NewRequest(http.MethodPost, "/api/team/canvases", bytes.NewReader(body))
	req.Header.Set("Content-Type", "application/json")
	if result := call(req, editorToken); result.Code != http.StatusOK {
		t.Fatalf("create audio canvas: %d %s", result.Code, result.Body.String())
	}
	commit := map[string]any{"revision": 1, "document": map[string]any{"nodes": []any{map[string]any{"id": "audio-node", "type": "audio", "metadata": map[string]any{"assetId": "audio-asset", "storageKey": "resource:" + audioID}}}, "connections": []any{}}}
	body, _ = json.Marshal(commit)
	req = httptest.NewRequest(http.MethodPut, "/api/team/canvases/audio-canvas", bytes.NewReader(body))
	req.Header.Set("Content-Type", "application/json")
	if result := call(req, editorToken); result.Code != http.StatusOK {
		t.Fatalf("save audio canvas: %d %s", result.Code, result.Body.String())
	}
	if err := service.UpdateMember(first.ID, editor.ID, owner, team.RoleEditor, teamBool(false)); err != nil {
		t.Fatal(err)
	}
	if result := upload(editorToken, "image", "image.png", picture.Bytes()); result.Code != http.StatusUnauthorized {
		t.Fatalf("revoked upload: %d", result.Code)
	}
	if result := metadata(editorToken); result.Code != http.StatusUnauthorized {
		t.Fatalf("revoked metadata: %d", result.Code)
	}
	unsafe := upload(outsiderToken, "file", "example.html", []byte("<script>unsafe()</script>"))
	if unsafe.Code != http.StatusOK {
		t.Fatalf("file upload: %d %s", unsafe.Code, unsafe.Body.String())
	}
	if err := json.Unmarshal(unsafe.Body.Bytes(), &response); err != nil {
		t.Fatal(err)
	}
	file := call(httptest.NewRequest(http.MethodGet, "/api/team/resources/"+response.Data.ID+"/file", nil), outsiderToken)
	if file.Header().Get("Content-Disposition") != "attachment" || file.Header().Get("Content-Type") != "application/octet-stream" || !strings.Contains(file.Header().Get("Content-Security-Policy"), "sandbox") {
		t.Fatalf("unsafe file headers: %+v", file.Header())
	}
}
