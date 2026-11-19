package points

import (
	"errors"
	"testing"

	"infinite-canvas/backend/internal/model"

	"gorm.io/driver/sqlite"
	"gorm.io/gorm"
)

func TestTeamTextRatesDefaultVersioningAndQuote(t *testing.T) {
	db, err := gorm.Open(sqlite.Open("file:text_rates_test?mode=memory&cache=shared"), &gorm.Config{})
	if err != nil {
		t.Fatal(err)
	}
	sqlDB, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = sqlDB.Close() })
	if err := db.AutoMigrate(&model.SystemSetting{}); err != nil {
		t.Fatal(err)
	}
	service := New(db)
	initial, err := service.LoadTextRates()
	if err != nil || initial.Revision != 0 || len(initial.Items) != 0 {
		t.Fatalf("initial rates = %+v, %v", initial, err)
	}
	if _, err := service.QuoteText("fixture::text", 100); !errors.Is(err, ErrInvalid) {
		t.Fatalf("unpriced model quote = %v", err)
	}
	rate := TextRate{ModelKey: "fixture::text", PointsPerCall: 7, MaxOutputTokens: 200}
	saved, err := service.SaveTextRates(0, []TextRate{rate}, "fixture-admin")
	if err != nil || saved.Revision != 1 {
		t.Fatalf("save = %+v, %v", saved, err)
	}
	quote, err := service.QuoteText("fixture::text", 100)
	if err != nil || quote.Points != 7 || quote.MaxOutputTokens != 100 || quote.RateRevision != 1 {
		t.Fatalf("quote = %+v, %v", quote, err)
	}
	if _, err := service.QuoteText("fixture::text", 201); !errors.Is(err, ErrInvalid) {
		t.Fatalf("over-limit quote = %v", err)
	}
	if _, err := service.SaveTextRates(0, []TextRate{rate}, "fixture-admin"); !errors.Is(err, ErrConflict) {
		t.Fatalf("stale save = %v", err)
	}
	rate.PointsPerCall = 0
	if _, err := service.SaveTextRates(1, []TextRate{rate}, "fixture-admin"); err != nil {
		t.Fatal(err)
	}
	quote, err = service.QuoteText(rate.ModelKey, 1)
	if err != nil || quote.Points != 0 {
		t.Fatalf("explicit free rate = %+v, %v", quote, err)
	}
	if _, err := service.SaveTextRates(2, []TextRate{rate, rate}, "fixture-admin"); !errors.Is(err, ErrInvalid) {
		t.Fatalf("duplicate rate = %v", err)
	}
	if err := db.Model(&model.SystemSetting{}).Where("key = ?", textSettingKey).Update("value_json", `{"revision":2,"items":[{"modelKey":"fixture::text","pointsPerCall":-1,"maxOutputTokens":100}]}`).Error; err != nil {
		t.Fatal(err)
	}
	if _, err := service.QuoteText("fixture::text", 1); !errors.Is(err, ErrInvalid) {
		t.Fatalf("corrupt stored rate = %v", err)
	}
	for _, invalid := range []TextRate{
		{ModelKey: "fixture::text", PointsPerCall: -1, MaxOutputTokens: 1},
		{ModelKey: "fixture::text", PointsPerCall: 1, MaxOutputTokens: 0},
		{ModelKey: "text", PointsPerCall: 1, MaxOutputTokens: 1},
	} {
		if _, err := service.SaveTextRates(2, []TextRate{invalid}, "fixture-admin"); !errors.Is(err, ErrInvalid) {
			t.Fatalf("invalid rate %+v: %v", invalid, err)
		}
	}
}
