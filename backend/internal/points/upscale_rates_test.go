package points

import (
	"encoding/json"
	"errors"
	"strings"
	"testing"
)

func TestUpscaleRatesRequireConfiguredExactParametersAndVersion(t *testing.T) {
	svc := testService(t)
	image := UpscaleTarget{MediaType: "image", Mode: "precision", Model: "Standard V2", Scale: 2, OutputFormat: "png", SourceWidth: 1000, SourceHeight: 1000}
	if _, err := svc.QuoteUpscale(image); !errors.Is(err, ErrUpscaleRateNotConfigured) {
		t.Fatalf("unconfigured quote: %v", err)
	}
	rates := []UpscaleRate{
		{MediaType: "image", Mode: "precision", Model: "Standard V2", Scale: 2, OutputFormat: "png", MaxSourcePixels: 4000000, PointsPerUnit: 31, APICostMicros: 543210},
		{MediaType: "image", Mode: "precision", Model: "Standard V2", Scale: 2, OutputFormat: "png", MaxSourcePixels: 1000000, PointsPerUnit: 11, APICostMicros: 123456},
		{MediaType: "video", Mode: "generative", Model: "Starlight Fast 2", Scale: 3, OutputFormat: "mp4", MaxSourcePixels: 2073600, PointsPerUnit: 7, APICostMicros: 234567},
	}
	saved, err := svc.SaveUpscaleRates(0, rates, "owner")
	if err != nil || saved.Revision != 1 {
		t.Fatalf("save: %+v %v", saved, err)
	}
	quote, err := svc.QuoteUpscale(image)
	if err != nil || quote.Points != 11 || quote.MaxSourcePixels != 1000000 || quote.RateRevision != 1 || quote.APICostMicros != 123456 {
		t.Fatalf("image quote: %+v %v", quote, err)
	}
	image.SourceWidth++
	quote, err = svc.QuoteUpscale(image)
	if err != nil || quote.Points != 31 || quote.MaxSourcePixels != 4000000 {
		t.Fatalf("larger tier: %+v %v", quote, err)
	}
	for _, mutate := range []func(*UpscaleTarget){
		func(value *UpscaleTarget) { value.Scale = 3 },
		func(value *UpscaleTarget) { value.OutputFormat = "jpeg" },
		func(value *UpscaleTarget) { value.Mode, value.Model = "generative", "Wonder 3.5" },
		func(value *UpscaleTarget) { value.SourceWidth = 4001 },
	} {
		changed := image
		mutate(&changed)
		if _, err := svc.QuoteUpscale(changed); !errors.Is(err, ErrUpscaleRateNotConfigured) {
			t.Fatalf("unconfigured combination accepted: %+v %v", changed, err)
		}
	}
	video := UpscaleTarget{MediaType: "video", Mode: "generative", Model: "Starlight Fast 2", Scale: 3, OutputFormat: "mp4", SourceWidth: 1920, SourceHeight: 1080, DurationMs: 1501}
	quote, err = svc.QuoteUpscale(video)
	if err != nil || quote.Points != 11 || quote.APICostMicros != 352086 {
		t.Fatalf("video quote: %+v %v", quote, err)
	}
	encoded, err := json.Marshal(quote)
	if err != nil || strings.Contains(string(encoded), "apiCost") || strings.Contains(string(encoded), "234567") || strings.Contains(string(encoded), "352086") {
		t.Fatalf("member quote exposed cost: %s %v", encoded, err)
	}
	if _, err := svc.SaveUpscaleRates(0, rates, "other"); !errors.Is(err, ErrConflict) {
		t.Fatalf("stale revision accepted: %v", err)
	}
	rates[2].PointsPerUnit = 9
	if saved, err = svc.SaveUpscaleRates(1, rates, "owner"); err != nil || saved.Revision != 2 {
		t.Fatalf("updated rates: %+v %v", saved, err)
	}
	if updated, err := svc.QuoteUpscale(video); err != nil || updated.RateRevision != 2 || updated.Points != 14 {
		t.Fatalf("updated quote: %+v %v", updated, err)
	}
}

func TestUpscaleRatesRejectInvalidAndDuplicateConfigurations(t *testing.T) {
	svc := testService(t)
	rate := UpscaleRate{MediaType: "image", Mode: "precision", Model: "Standard V2", Scale: 2, OutputFormat: "png", MaxSourcePixels: 4000000, PointsPerUnit: 8, APICostMicros: 400000}
	invalid := []UpscaleRate{rate, rate, rate, rate, rate, rate, rate}
	invalid[0].MediaType = "video"
	invalid[1].Scale = 5
	invalid[2].OutputFormat = "mp4"
	invalid[3].MaxSourcePixels = 0
	invalid[4].PointsPerUnit = -1
	invalid[5].APICostMicros = -1
	invalid[6].MaxSourcePixels = 32768*32768 + 1
	for _, item := range invalid {
		if _, err := svc.SaveUpscaleRates(0, []UpscaleRate{item}, "owner"); !errors.Is(err, ErrInvalid) {
			t.Fatalf("invalid rate accepted: %+v %v", item, err)
		}
	}
	if _, err := svc.SaveUpscaleRates(0, []UpscaleRate{rate, rate}, "owner"); !errors.Is(err, ErrInvalid) {
		t.Fatalf("duplicate tier accepted: %v", err)
	}
	if _, err := svc.SaveUpscaleRates(0, nil, "owner"); !errors.Is(err, ErrInvalid) {
		t.Fatalf("missing items accepted: %v", err)
	}
	if _, err := svc.SaveUpscaleRates(0, []UpscaleRate{rate}, "owner"); err != nil {
		t.Fatal(err)
	}
	target := UpscaleTarget{MediaType: "image", Mode: "precision", Model: "Standard V2", Scale: 2, OutputFormat: "png", SourceWidth: 1000, SourceHeight: 1000}
	for _, mutate := range []func(*UpscaleTarget){
		func(value *UpscaleTarget) { value.SourceWidth = 0 },
		func(value *UpscaleTarget) { value.SourceHeight = 32769 },
		func(value *UpscaleTarget) { value.DurationMs = 1 },
		func(value *UpscaleTarget) { value.Model = "wrong" },
		func(value *UpscaleTarget) { value.OutputFormat = "" },
	} {
		changed := target
		mutate(&changed)
		if _, err := svc.QuoteUpscale(changed); !errors.Is(err, ErrInvalid) {
			t.Fatalf("invalid target accepted: %+v %v", changed, err)
		}
	}
}
