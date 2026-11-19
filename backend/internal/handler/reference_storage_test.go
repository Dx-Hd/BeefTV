package handler

import (
	"bytes"
	"encoding/json"
	"errors"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"testing"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/referencestorage"
	"infinite-canvas/backend/internal/workspace"

	"github.com/gin-gonic/gin"
)

func TestReferenceStorageSettingsRoundTripKeepsSecretServerSide(t *testing.T) {
	router, dir := newReferenceStorageTestRouter(t)

	fresh := referenceStorageRequest(t, router, http.MethodGet, nil)
	if fresh.Code != http.StatusOK {
		t.Fatalf("fresh status = %d body=%s", fresh.Code, fresh.Body.String())
	}
	if data := referenceStorageData(t, fresh); data["enabled"] != false || data["region"] != "auto" || data["hasSecret"] != false {
		t.Fatalf("unexpected defaults: %#v", data)
	}

	saved := referenceStorageRequest(t, router, http.MethodPut, referenceStoragePayload("r2-secret-key"))
	if saved.Code != http.StatusOK {
		t.Fatalf("save status = %d body=%s", saved.Code, saved.Body.String())
	}
	if data := referenceStorageData(t, saved); data["hasSecret"] != true || data["bucket"] != "fixture-media" {
		t.Fatalf("save did not project public config: %#v", data)
	}
	if bytes.Contains(saved.Body.Bytes(), []byte("r2-secret-key")) {
		t.Fatalf("save leaked secret: %s", saved.Body.String())
	}

	reread := referenceStorageRequest(t, router, http.MethodGet, nil)
	if reread.Code != http.StatusOK {
		t.Fatalf("reread status = %d body=%s", reread.Code, reread.Body.String())
	}
	if bytes.Contains(reread.Body.Bytes(), []byte("r2-secret-key")) {
		t.Fatalf("read leaked secret: %s", reread.Body.String())
	}
	if data := referenceStorageData(t, reread); data["hasSecret"] != true || data["endpoint"] != "https://1.1.1.1" {
		t.Fatalf("config not persisted: %#v", data)
	}

	blank := referenceStorageRequest(t, router, http.MethodPut, referenceStoragePayload(""))
	if blank.Code != http.StatusOK {
		t.Fatalf("blank secret status = %d body=%s", blank.Code, blank.Body.String())
	}
	stored, err := referencestorage.Load(dir)
	if err != nil || stored.SecretAccessKey != "r2-secret-key" {
		t.Fatalf("blank field lost the stored secret: %#v err=%v", stored, err)
	}
}

func TestReferenceStorageSettingsRejectsInvalidEditsWithoutLeakingSecrets(t *testing.T) {
	router, _ := newReferenceStorageTestRouter(t)
	if saved := referenceStorageRequest(t, router, http.MethodPut, referenceStoragePayload("first-secret")); saved.Code != http.StatusOK {
		t.Fatalf("save status = %d body=%s", saved.Code, saved.Body.String())
	}

	invalid := referenceStoragePayload("must-not-leak")
	invalid["bucket"] = "Invalid_Bucket"
	rejected := referenceStorageRequest(t, router, http.MethodPut, invalid)
	if rejected.Code != http.StatusBadRequest {
		t.Fatalf("invalid bucket status = %d body=%s", rejected.Code, rejected.Body.String())
	}
	if bytes.Contains(rejected.Body.Bytes(), []byte("must-not-leak")) || bytes.Contains(rejected.Body.Bytes(), []byte("first-secret")) {
		t.Fatalf("validation error leaked a secret: %s", rejected.Body.String())
	}

	rotated := referenceStoragePayload("")
	rotated["accessKeyId"] = "rotated-access"
	mismatch := referenceStorageRequest(t, router, http.MethodPut, rotated)
	if mismatch.Code != http.StatusBadRequest {
		t.Fatalf("rotated access key status = %d body=%s", mismatch.Code, mismatch.Body.String())
	}
	if bytes.Contains(mismatch.Body.Bytes(), []byte("first-secret")) {
		t.Fatalf("mismatch error leaked a secret: %s", mismatch.Body.String())
	}
}

func TestReferenceStorageTestRejectsDisabledConfigBeforeAnyUpload(t *testing.T) {
	router, _ := newReferenceStorageTestRouter(t)
	recorder := referenceStorageRequest(t, router, http.MethodPost, nil)
	if recorder.Code != http.StatusBadRequest {
		t.Fatalf("disabled test status = %d body=%s", recorder.Code, recorder.Body.String())
	}
	var envelope struct {
		Message string `json:"msg"`
	}
	if err := json.Unmarshal(recorder.Body.Bytes(), &envelope); err != nil {
		t.Fatal(err)
	}
	if envelope.Message != "请先启用参考素材对象存储" {
		t.Fatalf("unexpected message: %s", recorder.Body.String())
	}
}

func TestReferenceStorageSettingsStayOutOfHostedWorkspaces(t *testing.T) {
	gin.SetMode(gin.TestMode)
	dir := t.TempDir()
	router := gin.New()
	router.Use(WorkspaceMiddleware(workspace.Context{ID: "local", DataDir: dir}))
	RegisterReferenceStorageRoutes(router.Group("/api"), hostedReferenceStorage{dir: dir})
	for _, call := range []struct {
		method string
		body   map[string]any
	}{
		{http.MethodGet, nil},
		{http.MethodPut, referenceStoragePayload("hosted-secret")},
		{http.MethodPost, nil},
	} {
		recorder := referenceStorageRequest(t, router, call.method, call.body)
		if recorder.Code != http.StatusUnauthorized {
			t.Fatalf("%s status = %d body=%s", call.method, recorder.Code, recorder.Body.String())
		}
	}
	if _, err := os.Stat(filepath.Join(dir, "reference-storage.json")); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("hosted request touched local config: %v", err)
	}
}

type hostedReferenceStorage struct{ dir string }

func (s hostedReferenceStorage) IsLocalMode() bool { return false }
func (s hostedReferenceStorage) DataDir() string   { return s.dir }

func newReferenceStorageTestRouter(t *testing.T) (*gin.Engine, string) {
	t.Helper()
	gin.SetMode(gin.TestMode)
	dir := t.TempDir()
	router := gin.New()
	router.Use(WorkspaceMiddleware(workspace.Context{ID: "local", DataDir: dir}))
	RegisterReferenceStorageRoutes(router.Group("/api"), app.NewLocal(nil, dir))
	return router, dir
}

func referenceStoragePayload(secret string) map[string]any {
	return map[string]any{
		"enabled":         true,
		"endpoint":        "https://1.1.1.1",
		"bucket":          "fixture-media",
		"region":          "auto",
		"accessKeyId":     "fixture-access",
		"secretAccessKey": secret,
		"publicBaseURL":   "https://1.1.1.1",
	}
}

func referenceStorageRequest(t *testing.T, router *gin.Engine, method string, payload map[string]any) *httptest.ResponseRecorder {
	t.Helper()
	var body []byte
	if payload != nil {
		encoded, err := json.Marshal(payload)
		if err != nil {
			t.Fatal(err)
		}
		body = encoded
	}
	recorder := httptest.NewRecorder()
	request := httptest.NewRequest(method, "/api/settings/reference-storage", bytes.NewReader(body))
	request.Header.Set("Content-Type", "application/json")
	if method == http.MethodPost {
		request.URL.Path = "/api/settings/reference-storage/test"
	}
	router.ServeHTTP(recorder, request)
	return recorder
}

func referenceStorageData(t *testing.T, recorder *httptest.ResponseRecorder) map[string]any {
	t.Helper()
	var envelope struct {
		Data map[string]any `json:"data"`
	}
	if err := json.Unmarshal(recorder.Body.Bytes(), &envelope); err != nil {
		t.Fatal(err)
	}
	return envelope.Data
}
