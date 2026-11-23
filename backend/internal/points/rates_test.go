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

func testService(t *testing.T) *Service {
	t.Helper()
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
	return New(db)
}

func TestVideoReferenceCombinationsRequireExactPricing(t *testing.T) {
	svc := testService(t)
	rate := Rate{ModelKey: "channel::video", Resolution: "720p", PointsPerSecond: 27, APICostMicros: 550000, AllowGenerateAudio: true, AllowImageReferences: true, AllowVideoReferences: true, AllowAudioReferences: true}
	target := Target{Kind: "video", ModelKey: rate.ModelKey, Parameters: map[string]string{"size": "16:9", "vquality": "720p", "seconds": "5", "generateAudio": "true"}, ReferenceImages: 2, ReferenceVideos: 1, ReferenceAudios: 1}
	if _, err := svc.Save(0, []Rate{rate}, "owner"); err != nil {
		t.Fatal(err)
	}
	if quoted, err := svc.Quote(target); err != nil || quoted.Points != 135 {
		t.Fatalf("unmatched sound/reference combination did not use the per-second rate: %+v %v", quoted, err)
	}
	rate.ReferenceRates = []VideoReferenceRate{{ReferenceImages: 2, ReferenceVideos: 1, ReferenceAudios: 1, GenerateAudio: true, PointsPerSecond: 41, APICostMicros: 830000}}
	saved, err := svc.Save(1, []Rate{rate}, "owner")
	if err != nil || saved.ReferencePricingVersion != 1 {
		t.Fatalf("save combination: %+v %v", saved, err)
	}
	quoted, err := svc.Quote(target)
	if err != nil || quoted.Points != 205 || quoted.APICostMicros != 4150000 || quoted.ReferenceImages != 2 || quoted.ReferenceVideos != 1 || quoted.ReferenceAudios != 1 || !quoted.GenerateAudio {
		t.Fatalf("wrong combination quote: %+v %v", quoted, err)
	}
	for _, change := range []func(*Target){
		func(v *Target) { v.ReferenceImages = 1 },
		func(v *Target) { v.ReferenceVideos = 0 },
		func(v *Target) { v.ReferenceAudios = 2 },
	} {
		changed := target
		change(&changed)
		if quoted, err := svc.Quote(changed); err != nil || quoted.Points != 135 {
			t.Fatalf("other sound/reference combination did not use the per-second rate: %+v %v", changed, err)
		}
	}
	public, err := svc.PublicRates()
	encoded, marshalErr := json.Marshal(public)
	if err != nil || marshalErr != nil || strings.Contains(string(encoded), "830000") || strings.Contains(string(encoded), "apiCost") || len(public[0].ReferenceRates) != 1 {
		t.Fatalf("public combination pricing: %s %v %v", encoded, err, marshalErr)
	}
	duplicate := rate
	duplicate.ReferenceRates = append(append([]VideoReferenceRate{}, rate.ReferenceRates...), rate.ReferenceRates[0])
	if _, err := svc.Save(saved.Revision, []Rate{duplicate}, "owner"); !errors.Is(err, ErrInvalid) {
		t.Fatalf("duplicate combination accepted: %v", err)
	}
	negative := rate
	negative.ReferenceRates = []VideoReferenceRate{{ReferenceImages: -1, ReferenceVideos: 1, PointsPerSecond: 1}}
	if _, err := svc.Save(saved.Revision, []Rate{negative}, "owner"); !errors.Is(err, ErrInvalid) {
		t.Fatalf("invalid combination count accepted: %v", err)
	}
}

func TestImageAdvancedParametersRequireExactCombinationPricing(t *testing.T) {
	svc := testService(t)
	rate := ImageRate{ModelKey: "channel::image", Size: "1024x1024", Quality: "medium", PointsPerImage: 8, APICostMicros: 400000}
	target := Target{Kind: "image", ModelKey: rate.ModelKey, ReferenceImages: 1, HasMask: true, Parameters: map[string]string{"size": rate.Size, "quality": rate.Quality, "count": "1", "transparentBackground": "true"}}
	if _, err := svc.SaveImageRates(0, []ImageRate{rate}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, err := svc.Quote(target); !errors.Is(err, ErrInvalid) {
		t.Fatalf("unpriced masked transparent image accepted: %v", err)
	}
	rate.AdvancedRates = []ImageAdvancedRate{
		{ReferenceImages: 0, TransparentBackground: true, PointsPerImage: 10, APICostMicros: 600000},
		{ReferenceImages: 1, HasMask: true, PointsPerImage: 16, APICostMicros: 900000},
		{ReferenceImages: 1, HasMask: true, TransparentBackground: true, PointsPerImage: 20, APICostMicros: 1100000},
	}
	saved, err := svc.SaveImageRates(1, []ImageRate{rate}, "owner")
	if err != nil || saved.AdvancedPricingVersion != 1 {
		t.Fatalf("advanced image save: %+v %v", saved, err)
	}
	quote, err := svc.Quote(target)
	if err != nil || quote.Points != 20 || quote.APICostMicros != 1100000 || !quote.HasMask || !quote.TransparentBackground || !quote.AllowImageReferences {
		t.Fatalf("masked transparent image quote: %+v %v", quote, err)
	}
	target.Parameters["transparentBackground"] = "false"
	quote, err = svc.Quote(target)
	if err != nil || quote.Points != 16 || !quote.HasMask || quote.TransparentBackground {
		t.Fatalf("masked image quote: %+v %v", quote, err)
	}
	target.HasMask = false
	target.ReferenceImages = 0
	target.Parameters["transparentBackground"] = "true"
	quote, err = svc.Quote(target)
	if err != nil || quote.Points != 10 || quote.HasMask || !quote.TransparentBackground {
		t.Fatalf("transparent image quote: %+v %v", quote, err)
	}
	target.ReferenceImages = 1
	if _, err := svc.Quote(target); !errors.Is(err, ErrInvalid) {
		t.Fatalf("unpriced reference/transparent combination accepted: %v", err)
	}
	public, err := svc.PublicImageRates()
	encoded, marshalErr := json.Marshal(public)
	if err != nil || marshalErr != nil || strings.Contains(string(encoded), "apiCost") || strings.Contains(string(encoded), "1100000") || len(public[0].AdvancedRates) != 3 {
		t.Fatalf("public advanced rates: %s %v %v", encoded, err, marshalErr)
	}
	rate.AdvancedRates = append(rate.AdvancedRates, rate.AdvancedRates[0])
	if _, err := svc.SaveImageRates(saved.Revision, []ImageRate{rate}, "owner"); !errors.Is(err, ErrInvalid) {
		t.Fatalf("duplicate advanced combination accepted: %v", err)
	}
	rate.AdvancedRates = []ImageAdvancedRate{{HasMask: true, ReferenceImages: 0, PointsPerImage: 1}}
	if _, err := svc.SaveImageRates(saved.Revision, []ImageRate{rate}, "owner"); !errors.Is(err, ErrInvalid) {
		t.Fatalf("mask without source image accepted: %v", err)
	}
}

func TestEstimateDoesNotPriceUnconfiguredReferences(t *testing.T) {
	svc := testService(t)
	video := Rate{ModelKey: "channel::video", Resolution: "720p", PointsPerSecond: 27, APICostMicros: 550000}
	if _, err := svc.Save(0, []Rate{video}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, err := svc.SaveImageRates(0, []ImageRate{{ModelKey: "channel::image", Size: "1024x1024", Quality: "standard", PointsPerImage: 8, APICostMicros: 400000}}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, err := svc.SaveAudioRates(0, []AudioRate{{ModelKey: "channel::speech", Voice: "alloy", Format: "wav", PointsPerThousand: 1000, APICostMicrosPerThousand: 200000}}, "owner"); err != nil {
		t.Fatal(err)
	}
	targets := []Target{
		{Kind: "video", ModelKey: video.ModelKey, Parameters: map[string]string{"size": "16:9", "vquality": "720p", "seconds": "15"}, ReferenceImages: 1},
		{Kind: "image", ModelKey: "channel::image", Parameters: map[string]string{"size": "1024x1024", "quality": "standard"}, ReferenceImages: 1},
		{Kind: "audio", ModelKey: "channel::speech", Text: "你好", Parameters: map[string]string{"audioVoice": "alloy", "audioFormat": "wav"}, ReferenceAudios: 1},
	}
	result, err := svc.Estimate(targets)
	if err != nil || result.Summary.Unknown != 3 {
		t.Fatalf("unpriced references were estimated: %+v %v", result, err)
	}
	video.AllowImageReferences = true
	if _, err := svc.Save(1, []Rate{video}, "owner"); err != nil {
		t.Fatal(err)
	}
	result, err = svc.Estimate(targets)
	if err != nil || result.Summary.Priced != 1 || result.Summary.Unknown != 2 || result.Items[0].Amount == nil || *result.Items[0].Amount != 405 {
		t.Fatalf("configured video references were not estimated: %+v %v", result, err)
	}
}

func TestAudioAdvancedPricingRequiresExactCombination(t *testing.T) {
	svc := testService(t)
	rate := AudioRate{ModelKey: "fixture::speech", Voice: "voice", Format: "wav", PointsPerThousand: 1000, APICostMicrosPerThousand: 200000,
		AdvancedRates: []AudioAdvancedRate{
			{AudioSpeed: "1.50", AudioPitch: "2", AudioVolume: "0.8", ReferenceAudios: 1, PointsPerThousand: 2000, APICostMicrosPerThousand: 500000},
			{AudioSpeed: "1", AudioPitch: "0", AudioVolume: "1", ReferenceAudios: 2, SamePrice: true},
		}}
	if _, err := svc.SaveAudioRates(0, []AudioRate{rate}, "owner"); err != nil {
		t.Fatal(err)
	}
	target := Target{Kind: "audio", ModelKey: rate.ModelKey, Text: "你好🙂", Parameters: map[string]string{"audioVoice": "voice", "audioFormat": "wav", "audioSpeed": "1.5", "audioPitch": "2.0", "audioVolume": "0.80"}, ReferenceAudios: 1}
	quoted, err := svc.Quote(target)
	if err != nil || quoted.Points != 6 || quoted.APICostMicros != 1500 || quoted.ReferenceAudios != 1 || quoted.AudioSpeed != "1.5" {
		t.Fatalf("advanced quote: %+v %v", quoted, err)
	}
	estimate, err := svc.Estimate([]Target{target})
	if err != nil || estimate.Summary.Priced != 1 || estimate.Summary.Amount != 6 {
		t.Fatalf("advanced estimate: %+v %v", estimate, err)
	}
	for _, key := range []string{"audioSpeed", "audioPitch", "audioVolume"} {
		params := map[string]string{}
		for k, v := range target.Parameters {
			params[k] = v
		}
		params[key] = "3"
		changed := target
		changed.Parameters = params
		if _, err := svc.Quote(changed); !errors.Is(err, ErrInvalid) {
			t.Fatalf("unpriced %s accepted: %v", key, err)
		}
	}
	changed := target
	changed.ReferenceAudios = 2
	if _, err := svc.Quote(changed); !errors.Is(err, ErrInvalid) {
		t.Fatalf("unpriced reference count accepted: %v", err)
	}
	changed.Parameters = map[string]string{"audioVoice": "voice", "audioFormat": "wav"}
	quoted, err = svc.Quote(changed)
	if err != nil || quoted.Points != 3 || quoted.APICostMicros != 600 {
		t.Fatalf("same price quote: %+v %v", quoted, err)
	}
	rate.PointsPerThousand, rate.APICostMicrosPerThousand = 0, 0
	if _, err := svc.SaveAudioRates(1, []AudioRate{rate}, "owner"); err != nil {
		t.Fatal(err)
	}
	quoted, err = svc.Quote(changed)
	if err != nil || quoted.Points != 0 || quoted.APICostMicros != 0 {
		t.Fatalf("explicit zero same price: %+v %v", quoted, err)
	}
	changed.ReferenceImages = 1
	if _, err := svc.Quote(changed); !errors.Is(err, ErrInvalid) {
		t.Fatalf("image reference accepted: %v", err)
	}
	public, err := svc.PublicAudioRates()
	encoded, marshalErr := json.Marshal(public)
	if err != nil || marshalErr != nil || len(public) != 1 || len(public[0].AdvancedRates) != 2 || public[0].AdvancedRates[1].PointsPerThousand != 0 || strings.Contains(string(encoded), "apiCost") {
		t.Fatalf("public rates: %s %v %v", encoded, err, marshalErr)
	}
	rate.AdvancedRates = append(rate.AdvancedRates, AudioAdvancedRate{AudioSpeed: "1.5", AudioPitch: "2.00", AudioVolume: "0.80", ReferenceAudios: 1, SamePrice: true})
	if _, err := svc.SaveAudioRates(2, []AudioRate{rate}, "owner"); !errors.Is(err, ErrInvalid) {
		t.Fatalf("duplicate combination accepted: %v", err)
	}
}

func TestAudioAdvancedPricingAllowsExplicitMute(t *testing.T) {
	svc := testService(t)
	rate := AudioRate{ModelKey: "fixture::speech", Voice: "voice", Format: "mp3", PointsPerThousand: 1000, APICostMicrosPerThousand: 200000, AdvancedRates: []AudioAdvancedRate{{AudioSpeed: "1", AudioPitch: "0", AudioVolume: "0", PointsPerThousand: 500, APICostMicrosPerThousand: 100000}}}
	if _, err := svc.SaveAudioRates(0, []AudioRate{rate}, "owner"); err != nil {
		t.Fatal(err)
	}
	target := Target{Kind: "audio", ModelKey: rate.ModelKey, Text: "你好", Parameters: map[string]string{"audioVoice": "voice", "audioFormat": "mp3", "audioVolume": "0"}}
	quote, err := svc.Quote(target)
	if err != nil || quote.AudioVolume != "0" || quote.Points != 1 {
		t.Fatalf("explicit mute quote: %+v %v", quote, err)
	}
	rate.AdvancedRates[0].AudioVolume = "-1"
	if _, err := svc.SaveAudioRates(1, []AudioRate{rate}, "owner"); !errors.Is(err, ErrInvalid) {
		t.Fatalf("negative volume was accepted: %v", err)
	}
}

func TestAudioRatesCountUnicodeAndRequireExactParameters(t *testing.T) {
	svc := testService(t)
	rate := AudioRate{ModelKey: "channel::speech", Voice: "alloy", Format: "wav", PointsPerThousand: 1000, APICostMicrosPerThousand: 200000}
	target := Target{Kind: "audio", ModelKey: rate.ModelKey, Text: "你好🙂", Parameters: map[string]string{"audioVoice": rate.Voice, "audioFormat": rate.Format, "audioSpeed": "1"}}
	if _, err := svc.Quote(target); !errors.Is(err, ErrInvalid) {
		t.Fatalf("unconfigured audio was quoted: %v", err)
	}
	if _, err := svc.SaveAudioRates(0, []AudioRate{rate}, "owner"); err != nil {
		t.Fatal(err)
	}
	quoted, err := svc.Quote(target)
	if err != nil || quoted.Points != 3 || quoted.TextCharacters != 3 || quoted.APICostMicros != 600 {
		t.Fatalf("audio quote: %+v %v", quoted, err)
	}
	for _, params := range []map[string]string{
		{"audioVoice": "other", "audioFormat": "wav"},
		{"audioVoice": "alloy", "audioFormat": "mp3"},
		{"audioVoice": "alloy", "audioFormat": "wav", "audioSpeed": "1.5"},
		{"audioVoice": "alloy", "audioFormat": "wav", "audioInstructions": "calm"},
	} {
		target.Parameters = params
		if _, err := svc.Quote(target); !errors.Is(err, ErrInvalid) {
			t.Fatalf("unpriced audio accepted: %+v %v", params, err)
		}
	}
	if _, err := svc.SaveAudioRates(0, []AudioRate{rate}, "owner"); !errors.Is(err, ErrConflict) {
		t.Fatalf("stale audio rates accepted: %v", err)
	}
	public, err := svc.PublicAudioRates()
	encoded, marshalErr := json.Marshal(public)
	if err != nil || marshalErr != nil || strings.Contains(string(encoded), "200000") || strings.Contains(string(encoded), "apiCost") {
		t.Fatalf("public audio rates expose cost: %s %v %v", encoded, err, marshalErr)
	}
}

func TestImageRatesRequireExactPricedParameters(t *testing.T) {
	svc := testService(t)
	rate := ImageRate{ModelKey: "channel::image", Size: "1024x1024", Quality: "standard", PointsPerImage: 8, APICostMicros: 400000}
	if _, err := svc.Quote(Target{Kind: "image", ModelKey: rate.ModelKey, Parameters: map[string]string{"size": rate.Size, "quality": rate.Quality}}); !errors.Is(err, ErrInvalid) {
		t.Fatalf("unconfigured image was quoted: %v", err)
	}
	saved, err := svc.SaveImageRates(0, []ImageRate{rate}, "owner")
	if err != nil || saved.Revision != 1 {
		t.Fatalf("save image rates: %+v %v", saved, err)
	}
	target := Target{Kind: "image", ModelKey: rate.ModelKey, Parameters: map[string]string{"size": rate.Size, "quality": rate.Quality, "count": "1"}}
	quoted, err := svc.Quote(target)
	if err != nil || quoted.Points != 8 || quoted.APICostMicros != 400000 || quoted.Kind != "image" {
		t.Fatalf("image quote: %+v %v", quoted, err)
	}
	for _, parameters := range []map[string]string{
		{"size": rate.Size, "quality": "high"},
		{"size": "512x512", "quality": rate.Quality},
		{"size": rate.Size, "quality": rate.Quality, "count": "2"},
		{"size": rate.Size, "quality": rate.Quality, "transparentBackground": "true"},
	} {
		target.Parameters = parameters
		if _, err := svc.Quote(target); !errors.Is(err, ErrInvalid) {
			t.Fatalf("unpriced image parameters accepted: %+v %v", parameters, err)
		}
	}
	if _, err := svc.SaveImageRates(0, []ImageRate{rate}, "owner"); !errors.Is(err, ErrConflict) {
		t.Fatalf("stale image rates accepted: %v", err)
	}
	target.Parameters = map[string]string{"size": rate.Size, "quality": rate.Quality, "count": "1"}
	target.ReferenceImages = 1
	if _, err := svc.Quote(target); !errors.Is(err, ErrInvalid) {
		t.Fatalf("unconfirmed reference image was priced: %v", err)
	}
	rate.AllowReferenceImage = true
	if _, err := svc.SaveImageRates(1, []ImageRate{rate}, "owner"); err != nil {
		t.Fatal(err)
	}
	quoted, err = svc.Quote(target)
	if err != nil || quoted.Points != 8 || quoted.ReferenceImages != 1 || quoted.APICostMicros != 400000 {
		t.Fatalf("reference image quote: %+v %v", quoted, err)
	}
	estimate, err := svc.Estimate([]Target{target})
	if err != nil || estimate.Items[0].Amount == nil || *estimate.Items[0].Amount != 8 || !strings.Contains(estimate.Items[0].Basis, "1 张参考图") {
		t.Fatalf("reference image estimate: %+v %v", estimate, err)
	}
	for _, mutation := range []Target{
		{Kind: "image", ModelKey: rate.ModelKey, Parameters: target.Parameters, ReferenceImages: 2},
		{Kind: "image", ModelKey: rate.ModelKey, Parameters: target.Parameters, ReferenceVideos: 1},
		{Kind: "image", ModelKey: rate.ModelKey, Parameters: target.Parameters, ReferenceAudios: 1},
	} {
		if _, err := svc.Quote(mutation); !errors.Is(err, ErrInvalid) {
			t.Fatalf("unpriced reference accepted: %+v %v", mutation, err)
		}
	}
	public, err := svc.PublicImageRates()
	encoded, marshalErr := json.Marshal(public)
	if err != nil || marshalErr != nil || strings.Contains(string(encoded), "400000") || strings.Contains(string(encoded), "apiCost") {
		t.Fatalf("public image rates expose cost: %s %v %v", encoded, err, marshalErr)
	}
}

func TestImageMultiReferenceRatesRequireExactCount(t *testing.T) {
	svc := testService(t)
	rate := ImageRate{ModelKey: "channel::image", Size: "1024x1024", Quality: "standard", PointsPerImage: 8, APICostMicros: 400000, AllowReferenceImage: true, ReferenceRates: []ImageReferenceRate{{ReferenceImages: 2, PointsPerImage: 12, APICostMicros: 700000}}}
	if _, err := svc.SaveImageRates(0, []ImageRate{rate}, "owner"); err != nil {
		t.Fatal(err)
	}
	target := Target{Kind: "image", ModelKey: rate.ModelKey, Parameters: map[string]string{"size": rate.Size, "quality": rate.Quality}, ReferenceImages: 2}
	quote, err := svc.Quote(target)
	if err != nil || quote.ReferenceImages != 2 || quote.Points != 12 || quote.APICostMicros != 700000 {
		t.Fatalf("multi-reference quote: %+v %v", quote, err)
	}
	estimate, err := svc.Estimate([]Target{target})
	if err != nil || estimate.Items[0].Amount == nil || *estimate.Items[0].Amount != 12 || !strings.Contains(estimate.Items[0].Basis, "2 张参考图") {
		t.Fatalf("multi-reference estimate: %+v %v", estimate, err)
	}
	target.ReferenceImages = 1
	if quote, err := svc.Quote(target); err != nil || quote.Points != 8 {
		t.Fatalf("single-reference rate changed: %+v %v", quote, err)
	}
	target.ReferenceImages = 3
	if _, err := svc.Quote(target); !errors.Is(err, ErrInvalid) {
		t.Fatalf("unconfigured reference count priced: %v", err)
	}
	public, err := svc.PublicImageRates()
	raw, _ := json.Marshal(public)
	if err != nil || len(public) != 1 || len(public[0].ReferenceRates) != 1 || public[0].ReferenceRates[0].PointsPerImage != 12 || strings.Contains(string(raw), "apiCost") || strings.Contains(string(raw), "700000") {
		t.Fatalf("public multi-reference rates: %s %v", raw, err)
	}
	for _, references := range [][]ImageReferenceRate{
		{{ReferenceImages: 2, PointsPerImage: 12}, {ReferenceImages: 2, PointsPerImage: 13}},
		{{ReferenceImages: 1, PointsPerImage: 12}},
		{{ReferenceImages: 17, PointsPerImage: 12}},
		{{ReferenceImages: 2, PointsPerImage: -1}},
	} {
		rate.ReferenceRates = references
		if _, err := svc.SaveImageRates(1, []ImageRate{rate}, "owner"); !errors.Is(err, ErrInvalid) {
			t.Fatalf("invalid reference rate saved: %+v %v", references, err)
		}
	}
}

func TestIndependentRatesAndPublicEstimate(t *testing.T) {
	svc := testService(t)
	rates := []Rate{
		{ModelKey: "channel::video", Resolution: "480p", PointsPerSecond: 13, APICostMicros: 250000},
		{ModelKey: "channel::video", Resolution: "720P", PointsPerSecond: 27, APICostMicros: 550000},
	}
	saved, err := svc.Save(0, rates, "owner")
	if err != nil || saved.Revision != 1 {
		t.Fatalf("save = %+v, %v", saved, err)
	}
	targets := []Target{
		{ModelKey: "channel::video", Kind: "video", Parameters: map[string]string{"size": "16:9", "vquality": "480", "seconds": "15"}},
		{ModelKey: "channel::video", Kind: "video", Parameters: map[string]string{"size": "16:9", "vquality": "720p", "seconds": "15"}},
		{ModelKey: "another::video", Kind: "video", Parameters: map[string]string{"size": "16:9", "vquality": "720", "seconds": "15"}},
	}
	result, err := svc.Estimate(targets)
	if err != nil {
		t.Fatal(err)
	}
	if *result.Items[0].Amount != 195 || *result.Items[1].Amount != 405 || result.Items[2].Amount != nil || result.Summary.Amount != 600 || result.Summary.Unknown != 1 {
		t.Fatalf("unexpected estimates: %+v", result)
	}
	encoded, _ := json.Marshal(result)
	for _, forbidden := range []string{"apiCost", "250000", "550000", "0.25", "0.55", "CNY", "¥", "元"} {
		if strings.Contains(string(encoded), forbidden) {
			t.Fatalf("estimate exposes cost %q: %s", forbidden, encoded)
		}
	}
	rates[1].APICostMicros = 999999
	if _, err := svc.Save(1, rates, "owner"); err != nil {
		t.Fatal(err)
	}
	again, err := svc.Estimate(targets[:2])
	if err != nil || *again.Items[1].Amount != 405 {
		t.Fatalf("API cost must not change points: %+v, %v", again, err)
	}
}

func TestQuoteFreezesIndependentPointsAndPrivateCost(t *testing.T) {
	svc := testService(t)
	if _, err := svc.Save(0, []Rate{
		{ModelKey: "channel::video", Resolution: "480p", PointsPerSecond: 13, APICostMicros: 250000},
		{ModelKey: "channel::video", Resolution: "720p", PointsPerSecond: 27, APICostMicros: 550000},
	}, "owner"); err != nil {
		t.Fatal(err)
	}
	for _, item := range []struct {
		resolution string
		seconds    string
		points     int64
		cost       int64
	}{
		{"480", "15", 195, 3750000},
		{"720", "15", 405, 8250000},
		{"720", "0.001", 1, 550},
	} {
		quote, err := svc.Quote(Target{ModelKey: "channel::video", Kind: "video", Parameters: map[string]string{"vquality": item.resolution, "seconds": item.seconds}})
		if err != nil || quote.RateRevision != 1 || quote.Points != item.points || quote.APICostMicros != item.cost {
			t.Fatalf("quote: %+v %v", quote, err)
		}
		encoded, err := json.Marshal(quote)
		if err != nil || strings.Contains(string(encoded), "apiCost") || strings.Contains(string(encoded), "8250000") {
			t.Fatalf("quote exposed private cost: %s %v", encoded, err)
		}
	}
	for _, value := range []string{"0", "NaN", "Inf", "3601", "0.0001"} {
		if _, err := svc.Quote(Target{ModelKey: "channel::video", Kind: "video", Parameters: map[string]string{"vquality": "720", "seconds": value}}); !errors.Is(err, ErrInvalid) {
			t.Fatalf("invalid duration %q: %v", value, err)
		}
	}
}

func TestReferenceMediaPricingRequiresExplicitConfiguration(t *testing.T) {
	svc := testService(t)
	rate := Rate{ModelKey: "channel::video", Resolution: "720p", PointsPerSecond: 27, APICostMicros: 550000}
	if _, err := svc.Save(0, []Rate{rate}, "owner"); err != nil {
		t.Fatal(err)
	}
	target := Target{ModelKey: rate.ModelKey, Kind: "video", Parameters: map[string]string{"size": "16:9", "vquality": "720p", "seconds": "15"}}
	quote, err := svc.Quote(target)
	if err != nil || quote.AllowImageReferences || quote.AllowVideoReferences || quote.AllowAudioReferences {
		t.Fatalf("unconfirmed reference pricing enabled: %+v %v", quote, err)
	}
	rate.AllowImageReferences = true
	rate.AllowVideoReferences = true
	rate.AllowAudioReferences = true
	if _, err := svc.Save(1, []Rate{rate}, "owner"); err != nil {
		t.Fatal(err)
	}
	quote, err = svc.Quote(target)
	public, publicErr := svc.PublicRates()
	if err != nil || publicErr != nil || !quote.AllowImageReferences || !quote.AllowVideoReferences || !quote.AllowAudioReferences || quote.Points != 405 || quote.APICostMicros != 8250000 || len(public) != 1 || !public[0].AllowImageReferences || !public[0].AllowVideoReferences || !public[0].AllowAudioReferences {
		t.Fatalf("configured reference pricing: quote=%+v public=%+v errors=%v, %v", quote, public, err, publicErr)
	}
	encoded, err := json.Marshal(public)
	if err != nil || strings.Contains(string(encoded), "550000") || strings.Contains(string(encoded), "apiCost") {
		t.Fatalf("public reference rate exposed cost: %s %v", encoded, err)
	}
}

func TestUnspecifiedResolutionDoesNotAssumeAConfiguredTier(t *testing.T) {
	svc := testService(t)
	if _, err := svc.Save(0, []Rate{{ModelKey: "channel::video", Resolution: "720p", PointsPerSecond: 27, APICostMicros: 550000}}, "owner"); err != nil {
		t.Fatal(err)
	}
	for _, quality := range []string{"auto", "high", "medium", "low", "2k", "4k"} {
		got, err := svc.Estimate([]Target{{ModelKey: "channel::video", Kind: "video", Parameters: map[string]string{"vquality": quality, "seconds": "15"}}})
		if err != nil || got.Items[0].Amount != nil || got.Summary.Unknown != 1 {
			t.Fatalf("resolution %q was guessed: %+v %v", quality, got, err)
		}
	}
}

func TestVideoAudioRequiresExplicitSamePrice(t *testing.T) {
	svc := testService(t)
	rate := Rate{ModelKey: "channel::video", Resolution: "720p", PointsPerSecond: 27, APICostMicros: 550000}
	if _, err := svc.Save(0, []Rate{rate}, "owner"); err != nil {
		t.Fatal(err)
	}
	target := Target{ModelKey: rate.ModelKey, Kind: "video", Parameters: map[string]string{"size": "16:9", "vquality": "720p", "seconds": "15", "generateAudio": "true"}}
	if _, err := svc.Quote(target); !errors.Is(err, ErrInvalid) {
		t.Fatalf("unconfirmed audio was quoted: %v", err)
	}
	rate.AllowGenerateAudio = true
	if _, err := svc.Save(1, []Rate{rate}, "owner"); err != nil {
		t.Fatal(err)
	}
	quoted, err := svc.Quote(target)
	if err != nil || !quoted.GenerateAudio || quoted.Points != 405 || quoted.APICostMicros != 8250000 {
		t.Fatalf("audio quote: %+v %v", quoted, err)
	}
	public, err := svc.PublicRates()
	if err != nil || len(public) != 1 || !public[0].AllowGenerateAudio {
		t.Fatalf("audio rate was not visible: %+v %v", public, err)
	}
	for _, ref := range []Target{
		{ModelKey: target.ModelKey, Kind: "video", Parameters: target.Parameters, ReferenceImages: 1},
		{ModelKey: target.ModelKey, Kind: "video", Parameters: target.Parameters, ReferenceVideos: 1},
		{ModelKey: target.ModelKey, Kind: "video", Parameters: target.Parameters, ReferenceAudios: 1},
	} {
		if quoted, err := svc.Quote(ref); err != nil || quoted.Points != 405 {
			t.Fatalf("audio with references did not use the per-second rate: %+v %v", ref, err)
		}
	}
	estimate, err := svc.Estimate([]Target{target})
	if err != nil || estimate.Items[0].Amount == nil || !strings.Contains(estimate.Items[0].Basis, "生成声音") {
		t.Fatalf("audio estimate: %+v %v", estimate, err)
	}
}

func TestPortraitVideoRequiresExplicitSamePrice(t *testing.T) {
	svc := testService(t)
	rate := Rate{ModelKey: "channel::video", Resolution: "720p", PointsPerSecond: 27, APICostMicros: 550000}
	if _, err := svc.Save(0, []Rate{rate}, "owner"); err != nil {
		t.Fatal(err)
	}
	target := Target{ModelKey: rate.ModelKey, Kind: "video", Parameters: map[string]string{"size": "9:16", "vquality": "720p", "seconds": "15"}}
	if _, err := svc.Quote(target); !errors.Is(err, ErrInvalid) {
		t.Fatalf("unconfirmed portrait rate was quoted: %v", err)
	}
	rate.AllowPortrait = true
	if _, err := svc.Save(1, []Rate{rate}, "owner"); err != nil {
		t.Fatal(err)
	}
	quote, err := svc.Quote(target)
	if err != nil || quote.AspectRatio != "9:16" || quote.Points != 405 || quote.APICostMicros != 8250000 {
		t.Fatalf("portrait quote: %+v %v", quote, err)
	}
	public, err := svc.PublicRates()
	if err != nil || len(public) != 1 || !public[0].AllowPortrait {
		t.Fatalf("portrait setting not visible to members: %+v %v", public, err)
	}
	encoded, err := json.Marshal(public)
	if err != nil || strings.Contains(string(encoded), "apiCost") || strings.Contains(string(encoded), "550000") {
		t.Fatalf("portrait public rate exposed cost: %s %v", encoded, err)
	}
	for _, size := range []string{"", "1:1", "4:3", "1280x720"} {
		target.Parameters["size"] = size
		estimate, err := svc.Estimate([]Target{target})
		if err != nil || estimate.Summary.Unknown != 1 || estimate.Items[0].Amount != nil {
			t.Fatalf("unknown ratio %q was estimated: %+v %v", size, estimate, err)
		}
	}
}

func TestRateValidationAndConcurrentEditGuard(t *testing.T) {
	svc := testService(t)
	rate := Rate{ModelKey: "channel::model", Resolution: "480", PointsPerSecond: 13, APICostMicros: 250000}
	if _, err := svc.Save(0, []Rate{rate}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, err := svc.Save(0, []Rate{rate}, "owner"); !errors.Is(err, ErrConflict) {
		t.Fatalf("stale save: %v", err)
	}
	if _, err := svc.Save(1, []Rate{rate, rate}, "owner"); !errors.Is(err, ErrInvalid) {
		t.Fatalf("duplicate save: %v", err)
	}
	rate.PointsPerSecond = -1
	if _, err := svc.Save(1, []Rate{rate}, "owner"); !errors.Is(err, ErrInvalid) {
		t.Fatalf("negative rate: %v", err)
	}
	loaded, err := svc.Load()
	if err != nil || loaded.Revision != 1 || len(loaded.Items) != 1 || loaded.Items[0].PointsPerSecond != 13 {
		t.Fatalf("invalid update changed rates: %+v, %v", loaded, err)
	}
}

func TestEstimateUnknownAndFractionalDuration(t *testing.T) {
	svc := testService(t)
	if _, err := svc.Save(0, []Rate{
		{ModelKey: "c::m", Resolution: "720p", PointsPerSecond: 27},
		{ModelKey: "c::m", Resolution: "2K", PointsPerSecond: 50},
		{ModelKey: "c::m", Resolution: "768p竖", PointsPerSecond: 20, AllowPortrait: true},
	}, "owner"); err != nil {
		t.Fatal(err)
	}
	result, err := svc.Estimate([]Target{
		{ModelKey: "c::m", Kind: "video", Parameters: map[string]string{"size": "16:9", "vquality": "720", "seconds": "1.5"}},
		{ModelKey: "c::m", Kind: "video", Parameters: map[string]string{"size": "16:9", "vquality": "720", "seconds": "NaN"}},
		{ModelKey: "c::m", Kind: "image"},
		{ModelKey: "c::m", Kind: "video", Parameters: map[string]string{"size": "16:9", "vquality": "2k", "seconds": "2"}},
		{ModelKey: "c::m", Kind: "video", Parameters: map[string]string{"size": "9:16", "vquality": "768p竖", "seconds": "2"}},
	})
	if err != nil || *result.Items[0].Amount != 41 || result.Summary.Unknown != 2 || *result.Items[3].Amount != 100 || *result.Items[4].Amount != 40 {
		t.Fatalf("unexpected estimates: %+v, %v", result, err)
	}
}
