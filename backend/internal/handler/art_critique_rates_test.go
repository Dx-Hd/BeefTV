package handler

import (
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

func TestArtCritiqueRateRoutesRequireLocalAdmin(t *testing.T) {
	gin.SetMode(gin.TestMode)
	db, err := gorm.Open(sqlite.Open(filepath.Join(t.TempDir(), "art-admin.db")), &gorm.Config{Logger: logger.Default.LogMode(logger.Silent)})
	if err != nil {
		t.Fatal(err)
	}
	conn, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = conn.Close() })
	if err := db.AutoMigrate(&model.SystemSetting{}); err != nil {
		t.Fatal(err)
	}
	owners := &rateOwners{role: model.UserRoleAdmin}
	router := gin.New()
	router.Use(RuntimeDependenciesMiddleware(RuntimeDependencies{DesktopTrust: func(req *http.Request) bool { return req.Header.Get("X-Test-Trusted") == "yes" }}))
	RegisterArtCritiqueRateRoutes(router.Group("/api"), owners, points.New(db))
	request := func(method, body string, headers map[string]string, external bool) *httptest.ResponseRecorder {
		req := httptest.NewRequest(method, "http://localhost:8080/api/settings/art-critique-point-rates", strings.NewReader(body))
		req.RemoteAddr = "127.0.0.1:4000"
		req.Header.Set("Content-Type", "application/json")
		for key, value := range headers {
			req.Header.Set(key, value)
		}
		if external {
			req = WithExternalBusinessPrincipal(req, false)
		}
		response := httptest.NewRecorder()
		router.ServeHTTP(response, req)
		return response
	}
	body := `{"revision":0,"items":[{"modelKey":"fixture::vision","stage":"analyze_art_scene","pointsPerCall":0,"apiCostMicros":123456,"maxOutputTokens":1000,"maxRequestBytes":4096,"maxImageBytes":10000,"maxImagePixels":20000}]}`
	trusted := map[string]string{"X-Test-Trusted": "yes"}
	for _, headers := range []map[string]string{nil, {"X-Test-Trusted": "yes", "X-Beeftv-Client": "agent"}, {"X-Test-Trusted": "yes", "Origin": "https://attacker.example"}} {
		if response := request("PUT", body, headers, false); response.Code != http.StatusForbidden {
			t.Fatalf("untrusted write: %d", response.Code)
		}
	}
	if response := request("GET", "", trusted, true); response.Code != http.StatusForbidden {
		t.Fatalf("external read: %d", response.Code)
	}
	owners.role = model.UserRoleUser
	if response := request("GET", "", trusted, false); response.Code != http.StatusForbidden {
		t.Fatalf("member read: %d", response.Code)
	}
	if response := request("PUT", body, trusted, false); response.Code != http.StatusForbidden {
		t.Fatalf("member write: %d", response.Code)
	}
	owners.role = model.UserRoleAdmin
	for _, invalid := range []string{strings.Replace(body, `,"pointsPerCall":0`, "", 1), strings.Replace(body, `,"apiCostMicros":123456`, "", 1), strings.Replace(body, `,"maxImagePixels":20000`, "", 1)} {
		if response := request("PUT", invalid, trusted, false); response.Code != http.StatusBadRequest {
			t.Fatalf("incomplete accepted: %d %s", response.Code, response.Body.String())
		}
	}
	if response := request("PUT", body, trusted, false); response.Code != http.StatusOK {
		t.Fatalf("save: %d %s", response.Code, response.Body.String())
	}
	if response := request("PUT", body, trusted, false); response.Code != http.StatusConflict {
		t.Fatalf("stale: %d", response.Code)
	}
	if response := request("GET", "", trusted, false); response.Code != http.StatusOK || !strings.Contains(response.Body.String(), `"apiCostMicros":123456`) {
		t.Fatalf("admin read: %d %s", response.Code, response.Body.String())
	}
}
