package operations

import (
	"encoding/json"
	"path/filepath"
	"strings"
	"testing"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/modelcatalog"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/pricing"

	"gorm.io/driver/sqlite"
	"gorm.io/gorm"
	"gorm.io/gorm/logger"
)

type estimateProbe struct {
	proposeProbe
	catalog *modelcatalog.CatalogResponse
	service *points.Service
}

func (p *estimateProbe) AgentModelCatalog() (*modelcatalog.CatalogResponse, error) {
	return p.catalog, nil
}

func testPointService(t *testing.T, rates ...points.Rate) *points.Service {
	t.Helper()
	db, err := gorm.Open(sqlite.Open(filepath.Join(t.TempDir(), "points.db")), &gorm.Config{Logger: logger.Default.LogMode(logger.Silent)})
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
	service := points.New(db)
	if _, err := service.Save(0, rates, "owner"); err != nil {
		t.Fatal(err)
	}
	return service
}

func estimateCatalog(t *testing.T) *modelcatalog.CatalogResponse {
	t.Helper()
	table, ok := pricing.Normalize(json.RawMessage(`{"mode":"per_request","per_request_cny":0.35,"display_kind":"image"}`))
	if !ok {
		t.Fatal("invalid catalog price fixture")
	}
	response := modelcatalog.NewCatalogResponse(modelcatalog.CatalogSourceSystem, nil, []modelcatalog.PublicChannelCatalog{{
		ID: "channel", Models: []modelcatalog.PublicChannelModel{
			{ID: "video", ModelKey: "video", Capability: "video", Pricing: table, VideoPricing: map[string]any{"currency": "CNY", "rate": 0.55},
				CapabilityConfig: map[string]any{"video": map[string]any{"ratios": []any{"16:9", "9:16"}, "defaultRatio": "16:9", "defaultResolution": "720p", "duration": map[string]any{"selection": "list", "values": []any{5, 15}, "default": 15}}}},
			{ID: "image", ModelKey: "image", Capability: "image", Pricing: table},
		},
	}})
	return &response
}

func TestGenerationEstimateUsesPointsWithoutExposingCost(t *testing.T) {
	service := testPointService(t,
		points.Rate{ModelKey: "channel::video", Resolution: "480p", PointsPerSecond: 13, APICostMicros: 250000},
		points.Rate{ModelKey: "channel::video", Resolution: "720p", PointsPerSecond: 27, APICostMicros: 550000},
	)
	probe := &estimateProbe{catalog: estimateCatalog(t), service: service}
	got := EstimateGenerationCost(probe, probe.service, []EstimateTarget{
		{ModelKey: "channel::video", Kind: "video", Parameters: map[string]string{"vquality": "480p", "seconds": "15"}},
		{ModelKey: "channel::video", Kind: "video"},
		{ModelKey: "channel::image", Kind: "image"},
	})
	if *got.Items[0].Amount != 195 || *got.Items[1].Amount != 405 || got.Items[2].Amount != nil || got.Summary.Amount != 600 || got.Summary.Unknown != 1 {
		t.Fatalf("estimates: %+v", got)
	}
	portrait := EstimateGenerationCost(probe, probe.service, []EstimateTarget{{ModelKey: "channel::video", Kind: "video", Parameters: map[string]string{"size": "9:16"}}})
	if portrait.Summary.Unknown != 1 || portrait.Items[0].Amount != nil {
		t.Fatalf("unpriced portrait used landscape default: %+v", portrait)
	}
	raw, _ := json.Marshal(got)
	for _, forbidden := range []string{"CNY", "¥", "元", "250000", "550000", "0.55", "pricing"} {
		if strings.Contains(string(raw), forbidden) {
			t.Fatalf("estimate exposed cost %q: %s", forbidden, raw)
		}
	}
}

func TestOpGenerationProposeCarriesPoints(t *testing.T) {
	probe := &estimateProbe{catalog: estimateCatalog(t), service: testPointService(t, points.Rate{ModelKey: "channel::video", Resolution: "480p", PointsPerSecond: 13, APICostMicros: 250000})}
	probe.doc = proposeCanvas(t, []map[string]any{{"id": "n1", "type": "video", "title": "n1", "metadata": map[string]any{"prompt": "prompt", "vquality": "480p", "seconds": "15"}}})
	probe.resolve = func(string, string) (AssistantGenerationModel, error) {
		return AssistantGenerationModel{Display: "video", ModelKey: "channel::video", Revision: 1}, nil
	}
	result, err := opCanvasGenerationPropose(&Context{UserID: "owner", Domain: probe, Points: probe.service}, json.RawMessage(`{"canvasId":"c1","nodeIds":["n1"],"kind":"video"}`))
	if err != nil {
		t.Fatal(err)
	}
	payload := result.(map[string]any)
	summary := payload["estimate"].(points.Summary)
	targets := payload["targets"].([]map[string]any)
	item := targets[0]["estimate"].(points.Estimate)
	if summary.Amount != 195 || item.Amount == nil || *item.Amount != 195 {
		t.Fatalf("proposal: %#v", payload)
	}
	raw, _ := json.Marshal(payload)
	for _, forbidden := range []string{"pricing", "CNY", "¥", "0.55", "250000"} {
		if strings.Contains(string(raw), forbidden) {
			t.Fatalf("proposal exposed cost %q: %s", forbidden, raw)
		}
	}
}

func TestGenerationEstimateOpRejectsUnknownKinds(t *testing.T) {
	registry := &Registry{}
	registerGenerationEstimateOp(registry)
	op := registry.ops["generation.estimate"]
	probe := &estimateProbe{catalog: estimateCatalog(t), service: testPointService(t)}
	if _, err := op.Handler(&Context{Domain: probe}, json.RawMessage(`{"targets":[{"modelKey":"channel::image","kind":"text"}]}`)); err == nil {
		t.Fatal("a text target was accepted")
	}
	large := make([]EstimateTarget, 250)
	for i := range large {
		large[i] = EstimateTarget{ModelKey: "channel::image", Kind: "image"}
	}
	raw, _ := json.Marshal(map[string]any{"targets": large})
	result, err := op.Handler(&Context{Domain: probe}, raw)
	if err != nil {
		t.Fatal(err)
	}
	if got := result.(GenerationEstimate); got.Summary.Unknown != 250 {
		t.Fatalf("unconfigured rates: %+v", got.Summary)
	}
}

func TestAdministratorCatalogReferenceRetainsPublishedPrice(t *testing.T) {
	probe := &estimateProbe{catalog: estimateCatalog(t), service: testPointService(t)}
	result := EstimatePublishedCatalogCost(probe, []EstimateTarget{{ModelKey: "channel::image", Kind: "image"}})
	if result.Items[0].Amount == nil || *result.Items[0].Amount != 0.35 {
		t.Fatalf("published reference: %+v", result)
	}
}

func TestModelCatalogExcludesPrices(t *testing.T) {
	probe := &estimateProbe{catalog: estimateCatalog(t), service: testPointService(t)}
	registry := &Registry{}
	registerModelCatalogOp(registry)
	for _, params := range []string{`{}`, `{"capability":"video"}`} {
		result, err := registry.ops["model.catalog"].Handler(&Context{Domain: probe}, json.RawMessage(params))
		if err != nil {
			t.Fatal(err)
		}
		raw, _ := json.Marshal(result)
		for _, forbidden := range []string{`"pricing"`, `"videoPricing"`, "CNY", "0.55"} {
			if strings.Contains(string(raw), forbidden) {
				t.Fatalf("catalog exposed cost %q: %s", forbidden, raw)
			}
		}
		if !strings.Contains(string(raw), "video") {
			t.Fatalf("catalog lost video: %s", raw)
		}
	}
}
