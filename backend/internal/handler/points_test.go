package handler

import (
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"testing"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/operations"
	"infinite-canvas/backend/internal/points"

	"github.com/gin-gonic/gin"
	"gorm.io/driver/sqlite"
	"gorm.io/gorm"
	"gorm.io/gorm/logger"
)

type rateOwners struct{ role model.UserRole }

func (o *rateOwners) WorkspaceOwner(string) (*model.User, error) {
	return &model.User{ID: "owner", Role: o.role}, nil
}
func (o *rateOwners) LocalWorkspaceOwner() (*model.User, error) { return o.WorkspaceOwner("") }

type rateCatalogOwners struct{ *rateOwners }

func (o *rateCatalogOwners) BindDomain(*gorm.DB) operations.Domain { return nil }

func TestPublishedCatalogPriceRequiresLocalAdmin(t *testing.T) {
	gin.SetMode(gin.TestMode)
	db, err := gorm.Open(sqlite.Open(filepath.Join(t.TempDir(), "reference.db")), &gorm.Config{Logger: logger.Default.LogMode(logger.Silent)})
	if err != nil {
		t.Fatal(err)
	}
	connection, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = connection.Close() })
	owners := &rateCatalogOwners{&rateOwners{role: model.UserRoleAdmin}}
	router := gin.New()
	router.Use(RuntimeDependenciesMiddleware(RuntimeDependencies{DesktopTrust: func(req *http.Request) bool { return req.Header.Get("X-Test-Trusted") == "yes" }}))
	RegisterPointRoutes(router.Group("/api"), owners, points.New(db))
	request := func(trusted bool, external bool) *httptest.ResponseRecorder {
		req := httptest.NewRequest("POST", "http://localhost:8080/api/settings/catalog-price-reference", strings.NewReader(`{"targets":[{"modelKey":"fixture::video","kind":"video"}]}`))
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
	if response := request(false, false); response.Code != http.StatusForbidden {
		t.Fatalf("untrusted: %d", response.Code)
	}
	if response := request(true, true); response.Code != http.StatusForbidden {
		t.Fatalf("external: %d", response.Code)
	}
	owners.role = model.UserRoleUser
	if response := request(true, false); response.Code != http.StatusForbidden {
		t.Fatalf("member: %d", response.Code)
	}
	owners.role = model.UserRoleAdmin
	if response := request(true, false); response.Code != http.StatusOK {
		t.Fatalf("admin: %d %s", response.Code, response.Body.String())
	}
}

func TestPointRateEndpointsEnforceAdminAndHideCosts(t *testing.T) {
	gin.SetMode(gin.TestMode)
	db, err := gorm.Open(sqlite.Open(filepath.Join(t.TempDir(), "points.db")), &gorm.Config{Logger: logger.Default.LogMode(logger.Silent)})
	if err != nil {
		t.Fatal(err)
	}
	if err := db.AutoMigrate(&model.SystemSetting{}); err != nil {
		t.Fatal(err)
	}
	connection, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = connection.Close() })
	owners := &rateOwners{role: model.UserRoleAdmin}
	router := gin.New()
	router.Use(RuntimeDependenciesMiddleware(RuntimeDependencies{DesktopTrust: func(req *http.Request) bool { return req.Header.Get("X-Test-Trusted") == "yes" }}))
	RegisterPointRoutes(router.Group("/api"), owners, points.New(db))
	request := func(method, path, body string, headers map[string]string, external bool) *httptest.ResponseRecorder {
		req := httptest.NewRequest(method, "http://localhost:8080"+path, strings.NewReader(body))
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
	body := `{"revision":0,"items":[{"modelKey":"channel::video","resolution":"720p","pointsPerSecond":27,"apiCostMicros":550000,"allowPortrait":true,"allowGenerateAudio":true,"allowImageReferences":true,"allowVideoReferences":true,"allowAudioReferences":true,"referenceRates":[{"referenceImages":2,"referenceVideos":1,"referenceAudios":1,"generateAudio":true,"pointsPerSecond":41,"apiCostMicros":830000}]},{"modelKey":"channel::video","resolution":"480p","pointsPerSecond":13,"apiCostMicros":250000}]}`
	for _, headers := range []map[string]string{nil, {"X-Test-Trusted": "yes", "X-Beeftv-Client": "agent"}, {"X-Test-Trusted": "yes", "Origin": "https://attacker.example"}} {
		if response := request("PUT", "/api/settings/point-rates", body, headers, false); response.Code != http.StatusForbidden {
			t.Fatalf("untrusted write accepted: %d", response.Code)
		}
	}
	if response := request("GET", "/api/settings/point-rates", "", map[string]string{"X-Test-Trusted": "yes"}, true); response.Code != http.StatusForbidden {
		t.Fatalf("external client read rates: %d", response.Code)
	}
	trusted := map[string]string{"X-Test-Trusted": "yes"}
	missingCost := `{"revision":0,"items":[{"modelKey":"channel::video","resolution":"720p","pointsPerSecond":27}]}`
	if response := request("PUT", "/api/settings/point-rates", missingCost, trusted, false); response.Code != http.StatusBadRequest {
		t.Fatalf("missing cost accepted: %d", response.Code)
	}
	missingCombinationCost := strings.Replace(body, `"pointsPerSecond":41,"apiCostMicros":830000`, `"pointsPerSecond":41`, 1)
	if response := request("PUT", "/api/settings/point-rates", missingCombinationCost, trusted, false); response.Code != http.StatusBadRequest {
		t.Fatalf("missing combination cost accepted: %d", response.Code)
	}
	if response := request("PUT", "/api/settings/point-rates", body, trusted, false); response.Code != http.StatusOK {
		t.Fatalf("trusted save failed: %d %s", response.Code, response.Body.String())
	}
	response := request("GET", "/api/settings/point-rates", "", trusted, false)
	var stored struct {
		Data points.Rates `json:"data"`
	}
	if response.Code != http.StatusOK || json.Unmarshal(response.Body.Bytes(), &stored) != nil || len(stored.Data.Items) != 2 {
		t.Fatalf("saved rates could not be read: %d %s", response.Code, response.Body.String())
	}
	if first, second := stored.Data.Items[0], stored.Data.Items[1]; !first.AllowPortrait || !first.AllowGenerateAudio || !first.AllowImageReferences || !first.AllowVideoReferences || !first.AllowAudioReferences || second.AllowPortrait || second.AllowGenerateAudio || second.AllowImageReferences || second.AllowVideoReferences || second.AllowAudioReferences {
		t.Fatalf("reference pricing was not preserved: %+v", stored.Data.Items)
	}
	if stored.Data.ReferencePricingVersion != 1 || len(stored.Data.Items[0].ReferenceRates) != 1 || stored.Data.Items[0].ReferenceRates[0].APICostMicros != 830000 {
		t.Fatalf("reference combination pricing was not preserved: %+v", stored.Data)
	}
	imageBody := `{"revision":0,"items":[{"modelKey":"channel::image","size":"1024x1024","quality":"standard","pointsPerImage":8,"apiCostMicros":400000,"allowReferenceImage":true,"referenceRates":[{"referenceImages":2,"pointsPerImage":12,"apiCostMicros":700000}],"advancedRates":[{"referenceImages":1,"hasMask":true,"transparentBackground":true,"pointsPerImage":20,"apiCostMicros":1100000}]}]}`
	if response := request("PUT", "/api/settings/image-point-rates", imageBody, nil, false); response.Code != http.StatusForbidden {
		t.Fatalf("untrusted image rates accepted: %d", response.Code)
	}
	if response := request("PUT", "/api/settings/image-point-rates", imageBody, trusted, false); response.Code != http.StatusOK {
		t.Fatalf("image rate save failed: %d %s", response.Code, response.Body.String())
	}
	if loaded, err := points.New(db).LoadImageRates(); err != nil || len(loaded.Items) != 1 || !loaded.Items[0].AllowReferenceImage || loaded.ReferencePricingVersion != 1 || len(loaded.Items[0].ReferenceRates) != 1 || loaded.Items[0].ReferenceRates[0].PointsPerImage != 12 || loaded.AdvancedPricingVersion != 1 || len(loaded.Items[0].AdvancedRates) != 1 || loaded.Items[0].AdvancedRates[0].APICostMicros != 1100000 {
		t.Fatalf("reference image pricing was not preserved: %+v %v", loaded, err)
	}
	audioBody := `{"revision":0,"items":[{"modelKey":"channel::speech","voice":"alloy","format":"wav","pointsPerThousand":1000,"apiCostMicrosPerThousand":200000}]}`
	if response := request("PUT", "/api/settings/audio-point-rates", audioBody, nil, false); response.Code != http.StatusForbidden {
		t.Fatalf("untrusted audio rates accepted: %d", response.Code)
	}
	if response := request("PUT", "/api/settings/audio-point-rates", audioBody, trusted, false); response.Code != http.StatusOK {
		t.Fatalf("audio rate save failed: %d %s", response.Code, response.Body.String())
	}
	advancedAudioBody := `{"revision":1,"items":[{"modelKey":"channel::speech","voice":"alloy","format":"wav","pointsPerThousand":1000,"apiCostMicrosPerThousand":200000,"advancedRates":[{"audioSpeed":"1.5","audioPitch":"2","audioVolume":"0.8","referenceAudios":1,"samePrice":false,"pointsPerThousand":2000,"apiCostMicrosPerThousand":500000},{"audioSpeed":"1","audioPitch":"0","audioVolume":"1","referenceAudios":2,"samePrice":true}]}]}`
	for _, invalid := range []string{
		strings.Replace(advancedAudioBody, `,"apiCostMicrosPerThousand":500000`, "", 1),
		strings.Replace(advancedAudioBody, `,"samePrice":false`, "", 1),
		strings.Replace(advancedAudioBody, `,"referenceAudios":1`, "", 1),
	} {
		if response := request("PUT", "/api/settings/audio-point-rates", invalid, trusted, false); response.Code != http.StatusBadRequest {
			t.Fatalf("incomplete audio pricing accepted: %d", response.Code)
		}
	}
	if response := request("PUT", "/api/settings/audio-point-rates", advancedAudioBody, trusted, false); response.Code != http.StatusOK {
		t.Fatalf("advanced audio save: %d %s", response.Code, response.Body.String())
	}
	if loaded, err := points.New(db).LoadAudioRates(); err != nil || len(loaded.Items) != 1 || len(loaded.Items[0].AdvancedRates) != 2 || loaded.Items[0].AdvancedRates[0].APICostMicrosPerThousand != 500000 || !loaded.Items[0].AdvancedRates[1].SamePrice {
		t.Fatalf("advanced audio not saved: %+v %v", loaded, err)
	}
	missingAdvancedCost := strings.Replace(strings.Replace(imageBody, `"revision":0`, `"revision":1`, 1), `"pointsPerImage":20,"apiCostMicros":1100000`, `"pointsPerImage":20`, 1)
	if response := request("PUT", "/api/settings/image-point-rates", missingAdvancedCost, trusted, false); response.Code != http.StatusBadRequest {
		t.Fatalf("missing advanced image cost was accepted: %d", response.Code)
	}
	missingReferenceCost := `{"revision":1,"items":[{"modelKey":"channel::image","size":"1024x1024","quality":"standard","pointsPerImage":8,"apiCostMicros":400000,"referenceRates":[{"referenceImages":2,"pointsPerImage":12}]}]}`
	if response := request("PUT", "/api/settings/image-point-rates", missingReferenceCost, trusted, false); response.Code != http.StatusBadRequest {
		t.Fatalf("missing multi-reference cost was accepted: %d", response.Code)
	}
	textBody := `{"revision":0,"items":[{"modelKey":"channel::text","pointsPerCall":0,"maxOutputTokens":2048}]}`
	for _, headers := range []map[string]string{nil, {"X-Test-Trusted": "yes", "X-Beeftv-Client": "agent"}, {"X-Test-Trusted": "yes", "Origin": "https://attacker.example"}} {
		if response := request("PUT", "/api/settings/text-point-rates", textBody, headers, false); response.Code != http.StatusForbidden {
			t.Fatalf("untrusted text rates accepted: %d", response.Code)
		}
	}
	if response := request("GET", "/api/settings/text-point-rates", "", trusted, true); response.Code != http.StatusForbidden {
		t.Fatalf("external client read text rates: %d", response.Code)
	}
	for _, invalid := range []string{
		strings.Replace(textBody, `,"pointsPerCall":0`, "", 1),
		strings.Replace(textBody, `,"maxOutputTokens":2048`, "", 1),
		strings.Replace(textBody, `"maxOutputTokens":2048`, `"maxOutputTokens":0`, 1),
	} {
		if response := request("PUT", "/api/settings/text-point-rates", invalid, trusted, false); response.Code != http.StatusBadRequest {
			t.Fatalf("incomplete text pricing accepted: %d %s", response.Code, response.Body.String())
		}
	}
	if response := request("PUT", "/api/settings/text-point-rates", textBody, trusted, false); response.Code != http.StatusOK {
		t.Fatalf("text rate save: %d %s", response.Code, response.Body.String())
	}
	if response := request("PUT", "/api/settings/text-point-rates", textBody, trusted, false); response.Code != http.StatusConflict {
		t.Fatalf("stale text rates accepted: %d %s", response.Code, response.Body.String())
	}
	if response := request("GET", "/api/settings/text-point-rates", "", trusted, false); response.Code != http.StatusOK || !strings.Contains(response.Body.String(), `"pointsPerCall":0`) || !strings.Contains(response.Body.String(), `"maxOutputTokens":2048`) {
		t.Fatalf("text rates not preserved: %d %s", response.Code, response.Body.String())
	}
	owners.role = model.UserRoleUser
	if response := request("GET", "/api/settings/text-point-rates", "", trusted, false); response.Code != http.StatusForbidden {
		t.Fatalf("non-admin read text rates: %d", response.Code)
	}
	if response := request("PUT", "/api/settings/text-point-rates", textBody, trusted, false); response.Code != http.StatusForbidden {
		t.Fatalf("non-admin wrote text rates: %d", response.Code)
	}
	if response := request("GET", "/api/settings/image-point-rates", "", trusted, false); response.Code != http.StatusForbidden {
		t.Fatalf("non-admin read image costs: %d", response.Code)
	}
	imageEstimate := request("POST", "/api/points/estimate", `{"targets":[{"modelKey":"channel::image","kind":"image","parameters":{"size":"1024x1024","quality":"standard"}}]}`, nil, false)
	if imageEstimate.Code != http.StatusOK || !strings.Contains(imageEstimate.Body.String(), "8 积分") || strings.Contains(imageEstimate.Body.String(), "400000") || strings.Contains(imageEstimate.Body.String(), "apiCost") {
		t.Fatalf("image estimate: %d %s", imageEstimate.Code, imageEstimate.Body.String())
	}
	if response := request("GET", "/api/settings/audio-point-rates", "", trusted, false); response.Code != http.StatusForbidden {
		t.Fatalf("non-admin read audio costs: %d", response.Code)
	}
	audioEstimate := request("POST", "/api/points/estimate", `{"targets":[{"modelKey":"channel::speech","kind":"audio","text":"你好🙂","parameters":{"audioVoice":"alloy","audioFormat":"wav","audioSpeed":"1"}}]}`, nil, false)
	if audioEstimate.Code != http.StatusOK || !strings.Contains(audioEstimate.Body.String(), "3 积分") || strings.Contains(audioEstimate.Body.String(), "200000") || strings.Contains(audioEstimate.Body.String(), "apiCost") {
		t.Fatalf("audio estimate: %d %s", audioEstimate.Code, audioEstimate.Body.String())
	}
	advancedEstimate := request("POST", "/api/points/estimate", `{"targets":[{"modelKey":"channel::speech","kind":"audio","text":"你好🙂","referenceAudios":1,"parameters":{"audioVoice":"alloy","audioFormat":"wav","audioSpeed":"1.5","audioPitch":"2","audioVolume":"0.8"}}]}`, nil, false)
	if advancedEstimate.Code != http.StatusOK || !strings.Contains(advancedEstimate.Body.String(), "6 积分") || strings.Contains(advancedEstimate.Body.String(), "500000") || strings.Contains(advancedEstimate.Body.String(), "apiCost") {
		t.Fatalf("advanced audio estimate: %d %s", advancedEstimate.Code, advancedEstimate.Body.String())
	}
	if response := request("GET", "/api/settings/point-rates", "", trusted, false); response.Code != http.StatusForbidden {
		t.Fatalf("non-admin read costs: %d", response.Code)
	}
	response = request("POST", "/api/points/estimate", `{"targets":[{"modelKey":"channel::video","kind":"video","parameters":{"size":"9:16","vquality":"720","seconds":"15"}}]}`, nil, false)
	if response.Code != http.StatusOK || !strings.Contains(response.Body.String(), "405 积分") {
		t.Fatalf("public estimate failed: %d %s", response.Code, response.Body.String())
	}
	for _, params := range []string{`{"vquality":"480","seconds":"15","size":"9:16"}`, `{"vquality":"720","seconds":"15"}`, `{"vquality":"720","seconds":"15","size":"1:1"}`} {
		unknown := request("POST", "/api/points/estimate", `{"targets":[{"modelKey":"channel::video","kind":"video","parameters":`+params+`}]}`, nil, false)
		if unknown.Code != http.StatusOK || !strings.Contains(unknown.Body.String(), "积分未配置") {
			t.Fatalf("unknown aspect ratio was priced: %d %s", unknown.Code, unknown.Body.String())
		}
	}
	for _, forbidden := range []string{"apiCost", "550000", "0.55", "¥", "元"} {
		if strings.Contains(response.Body.String(), forbidden) {
			t.Fatalf("public estimate exposes %q: %s", forbidden, response.Body.String())
		}
	}
}
