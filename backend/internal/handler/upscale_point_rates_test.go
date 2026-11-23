package handler

import (
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"testing"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"

	"github.com/gin-gonic/gin"
	"gorm.io/driver/sqlite"
	"gorm.io/gorm"
	"gorm.io/gorm/logger"
)

func TestUpscalePointRatesRequireTrustedOwnerAndVersion(t *testing.T) {
	gin.SetMode(gin.TestMode)
	db, err := gorm.Open(sqlite.Open(filepath.Join(t.TempDir(), "rates.db")), &gorm.Config{Logger: logger.Default.LogMode(logger.Silent)})
	if err != nil {
		t.Fatal(err)
	}
	connection, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = connection.Close() })
	if err := db.AutoMigrate(&model.SystemSetting{}); err != nil {
		t.Fatal(err)
	}
	owner := &rateOwners{role: model.UserRoleAdmin}
	router := gin.New()
	router.Use(RuntimeDependenciesMiddleware(RuntimeDependencies{DesktopTrust: func(req *http.Request) bool { return req.Header.Get("X-Test-Trusted") == "yes" }}))
	RegisterUpscalePointRoutes(router.Group("/api"), owner, points.New(db))
	call := func(method, body string, trusted, external bool) *httptest.ResponseRecorder {
		req := httptest.NewRequest(method, "http://localhost:8080/api/settings/upscale-point-rates", strings.NewReader(body))
		req.RemoteAddr = "127.0.0.1:4000"
		req.Header.Set("Content-Type", "application/json")
		if trusted {
			req.Header.Set("X-Test-Trusted", "yes")
		}
		if external {
			req = WithExternalBusinessPrincipal(req, false)
		}
		response := httptest.NewRecorder()
		router.ServeHTTP(response, req)
		return response
	}
	body := `{"revision":0,"items":[{"mediaType":"image","mode":"precision","model":"Standard V2","scale":2,"outputFormat":"png","maxSourcePixels":1048576,"pointsPerUnit":8,"apiCostMicros":400000}]}`
	if response := call("PUT", body, false, false); response.Code != http.StatusForbidden {
		t.Fatalf("untrusted save: %d", response.Code)
	}
	if response := call("GET", "", true, true); response.Code != http.StatusForbidden {
		t.Fatalf("external read: %d", response.Code)
	}
	owner.role = model.UserRoleUser
	if response := call("PUT", body, true, false); response.Code != http.StatusForbidden {
		t.Fatalf("non-owner save: %d", response.Code)
	}
	owner.role = model.UserRoleAdmin
	missingPoints := strings.Replace(body, `"pointsPerUnit":8,`, "", 1)
	if response := call("PUT", missingPoints, true, false); response.Code != http.StatusBadRequest {
		t.Fatalf("missing explicit points: %d", response.Code)
	}
	missingCost := strings.Replace(body, `,"apiCostMicros":400000`, "", 1)
	if response := call("PUT", missingCost, true, false); response.Code != http.StatusBadRequest {
		t.Fatalf("missing explicit cost: %d", response.Code)
	}
	if response := call("PUT", body, true, false); response.Code != http.StatusOK {
		t.Fatalf("owner save: %d %s", response.Code, response.Body.String())
	}
	if response := call("PUT", body, true, false); response.Code != http.StatusConflict {
		t.Fatalf("stale save: %d %s", response.Code, response.Body.String())
	}
	response := call("GET", "", true, false)
	var result struct {
		Data points.UpscaleRates `json:"data"`
	}
	if response.Code != http.StatusOK || json.Unmarshal(response.Body.Bytes(), &result) != nil || result.Data.Revision != 1 || len(result.Data.Items) != 1 || result.Data.Items[0].PointsPerUnit != 8 {
		t.Fatalf("owner read: %d %s", response.Code, response.Body.String())
	}
}
