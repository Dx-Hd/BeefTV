package points

import (
	"encoding/json"
	"errors"
	"path/filepath"
	"strings"
	"testing"

	"infinite-canvas/backend/internal/model"

	"gorm.io/driver/sqlite"
	"gorm.io/gorm"
	"gorm.io/gorm/logger"
)

func TestArtCritiqueRatesRequireExplicitVersionedStagePrices(t *testing.T) {
	db, err := gorm.Open(sqlite.Open(filepath.Join(t.TempDir(), "art-rates.db")), &gorm.Config{Logger: logger.Default.LogMode(logger.Silent)})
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
	service := New(db)
	stage := "analyze_art_scene"
	rate := ArtCritiqueRate{ModelKey: "fixture::vision", Stage: stage, PointsPerCall: 8, APICostMicros: 123456, MaxOutputTokens: 1000, MaxRequestBytes: 4096, MaxImageBytes: 10000, MaxImagePixels: 20000}
	if initial, err := service.LoadArtCritiqueRates(); err != nil || initial.Revision != 0 || len(initial.Items) != 0 {
		t.Fatalf("initial: %+v %v", initial, err)
	}
	if _, err := service.QuoteArtCritique(rate.ModelKey, stage, 10, 100, 200, 100); !errors.Is(err, ErrArtCritiqueRateNotConfigured) {
		t.Fatalf("unconfigured: %v", err)
	}
	if _, err := service.SaveTextRates(0, []TextRate{{ModelKey: rate.ModelKey, PointsPerCall: 1, MaxOutputTokens: 1000}}, "admin"); err != nil {
		t.Fatal(err)
	}
	if _, err := service.QuoteArtCritique(rate.ModelKey, stage, 10, 100, 200, 100); !errors.Is(err, ErrArtCritiqueRateNotConfigured) {
		t.Fatalf("text price reused: %v", err)
	}
	saved, err := service.SaveArtCritiqueRates(0, []ArtCritiqueRate{rate}, "admin")
	if err != nil || saved.Revision != 1 {
		t.Fatalf("save: %+v %v", saved, err)
	}
	quote, err := service.QuoteArtCritique(rate.ModelKey, stage, 4096, 10000, 20000, 1000)
	if err != nil || quote.Points != 8 || quote.RateRevision != 1 || quote.APICostMicros != 123456 {
		t.Fatalf("quote: %+v %v", quote, err)
	}
	public, err := json.Marshal(quote)
	if err != nil || strings.Contains(string(public), "123456") || strings.Contains(string(public), "apiCost") {
		t.Fatalf("cost leaked: %s %v", public, err)
	}
	for _, v := range []struct {
		stage         string
		request       int
		bytes, pixels int64
		output        int
	}{
		{"review_art_color", 1, 1, 1, 1}, {stage, 4097, 1, 1, 1}, {stage, 1, 10001, 1, 1}, {stage, 1, 1, 20001, 1}, {stage, 1, 1, 1, 1001},
	} {
		if _, err := service.QuoteArtCritique(rate.ModelKey, v.stage, v.request, v.bytes, v.pixels, v.output); !errors.Is(err, ErrArtCritiqueRateNotConfigured) {
			t.Fatalf("over limit or different stage: %+v %v", v, err)
		}
	}
	if _, err := service.SaveArtCritiqueRates(0, []ArtCritiqueRate{rate}, "admin"); !errors.Is(err, ErrConflict) {
		t.Fatalf("stale version: %v", err)
	}
	if _, err := service.SaveArtCritiqueRates(1, []ArtCritiqueRate{rate, rate}, "admin"); !errors.Is(err, ErrInvalid) {
		t.Fatalf("duplicate: %v", err)
	}
	for _, mutate := range []func(*ArtCritiqueRate){
		func(r *ArtCritiqueRate) { r.Stage = "unknown" }, func(r *ArtCritiqueRate) { r.PointsPerCall = -1 },
		func(r *ArtCritiqueRate) { r.MaxImagePixels = 0 }, func(r *ArtCritiqueRate) { r.MaxRequestBytes = 0 },
	} {
		bad := rate
		mutate(&bad)
		if _, err := service.SaveArtCritiqueRates(1, []ArtCritiqueRate{bad}, "admin"); !errors.Is(err, ErrInvalid) {
			t.Fatalf("invalid rate: %+v %v", bad, err)
		}
	}
	rate.PointsPerCall = 0
	if _, err := service.SaveArtCritiqueRates(1, []ArtCritiqueRate{rate}, "admin"); err != nil {
		t.Fatal(err)
	}
	if free, err := service.QuoteArtCritique(rate.ModelKey, stage, 1, 1, 1, 1); err != nil || free.RateRevision != 2 || free.Points != 0 {
		t.Fatalf("explicit free: %+v %v", free, err)
	}
	if err := db.Model(&model.SystemSetting{}).Where("key = ?", artCritiqueSettingKey).Update("value_json", `{"revision":2,"items":[{"modelKey":"fixture::vision","stage":"analyze_art_scene","maxOutputTokens":1,"maxRequestBytes":1,"maxImageBytes":1,"maxImagePixels":1}]}`).Error; err != nil {
		t.Fatal(err)
	}
	if _, err := service.QuoteArtCritique(rate.ModelKey, stage, 1, 1, 1, 1); !errors.Is(err, ErrInvalid) {
		t.Fatalf("missing stored price accepted: %v", err)
	}
}
