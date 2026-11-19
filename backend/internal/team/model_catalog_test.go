package team

import (
	"encoding/json"
	"errors"
	"net/http"
	"strings"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/modelcatalog"
	"infinite-canvas/backend/internal/operations"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/pricing"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

type catalogFixtureDomain struct {
	operations.Domain
	catalog *modelcatalog.CatalogResponse
	calls   int
	err     error
	onRead  func()
}

func (d *catalogFixtureDomain) AgentModelCatalog() (*modelcatalog.CatalogResponse, error) {
	d.calls++
	if d.onRead != nil {
		d.onRead()
	}
	return d.catalog, d.err
}

func (d *catalogFixtureDomain) ResolveAssistantGenerationModel(kind, key string) (operations.AssistantGenerationModel, error) {
	if strings.HasSuffix(key, "::unresolved") {
		return operations.AssistantGenerationModel{}, nil
	}
	return operations.AssistantGenerationModel{ModelKey: key}, nil
}

type catalogFixtureBinder struct{ domain *catalogFixtureDomain }

func (b catalogFixtureBinder) BindDomain(*gorm.DB) operations.Domain { return b.domain }

func catalogViewer(t *testing.T, service *Service, teamID string, owner Principal, login string) (model.TeamMember, string) {
	t.Helper()
	_, invite, err := service.Invite(teamID, owner, RoleViewer, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	member, token, err := service.Join(invite, login, login, "fixture-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	return member, token
}

func TestTeamModelCatalogFiltersAndProjects(t *testing.T) {
	service, db, group, owner := fixture(t)
	_, token := catalogViewer(t, service, group.ID, owner, "viewer")
	priceService := points.New(db)
	images := []points.ImageRate{
		{ModelKey: "channel::picture", Size: "1024x1024", Quality: "medium", PointsPerImage: 0, APICostMicros: 998877},
		{ModelKey: "channel::disabled", Size: "1024x1024", Quality: "medium", PointsPerImage: 1},
		{ModelKey: "channel::wrong-protocol", Size: "1024x1024", Quality: "medium", PointsPerImage: 1},
		{ModelKey: "channel::bad-price", Size: "1024x1024", Quality: "medium", PointsPerImage: 1},
		{ModelKey: "channel::unresolved", Size: "1024x1024", Quality: "medium", PointsPerImage: 1},
	}
	if _, err := priceService.SaveImageRates(0, images, "fixture-owner"); err != nil {
		t.Fatal(err)
	}
	images[3].APICostMicros = -1
	corrupt, _ := json.Marshal(points.ImageRates{Revision: 1, Items: images})
	if err := db.Model(&model.SystemSetting{}).Where("key = ?", "generation_image_point_rates").Update("value_json", string(corrupt)).Error; err != nil {
		t.Fatal(err)
	}
	videos := []points.Rate{{ModelKey: "channel::movie", Resolution: "720p", PointsPerSecond: 8, APICostMicros: 112233}}
	if _, err := priceService.Save(0, videos, "fixture-owner"); err != nil {
		t.Fatal(err)
	}
	videos = append(videos, points.Rate{ModelKey: "channel::bad-video", Resolution: "invalid resolution", PointsPerSecond: 1})
	corrupt, _ = json.Marshal(points.Rates{Revision: 1, Items: videos})
	if err := db.Model(&model.SystemSetting{}).Where("key = ?", "generation_point_rates").Update("value_json", string(corrupt)).Error; err != nil {
		t.Fatal(err)
	}
	audios := []points.AudioRate{{ModelKey: "channel::voice", Voice: "fixture-voice", Format: "mp3", PointsPerThousand: 7, APICostMicrosPerThousand: 445566}}
	if _, err := priceService.SaveAudioRates(0, audios, "fixture-owner"); err != nil {
		t.Fatal(err)
	}
	audios = append(audios, points.AudioRate{ModelKey: "channel::bad-audio", Voice: "fixture-voice", Format: "invalid", PointsPerThousand: 1})
	corrupt, _ = json.Marshal(points.AudioRates{Revision: 1, Items: audios})
	if err := db.Model(&model.SystemSetting{}).Where("key = ?", "generation_audio_point_rates").Update("value_json", string(corrupt)).Error; err != nil {
		t.Fatal(err)
	}
	catalog := modelcatalog.NewCatalogResponse(modelcatalog.CatalogSourceSystem, nil, []modelcatalog.PublicChannelCatalog{
		{ID: "channel", Models: []modelcatalog.PublicChannelModel{
			{ModelKey: "picture", DisplayName: "Picture", Capability: "image", Protocol: model.ChannelInterfaceOpenAIImage, Available: true, CapabilityConfig: map[string]any{"version": 1, "apiKey": "fixture-config-secret", "image": map[string]any{"apiKey": "fixture-nested-secret", "maxOutputs": 1}}, VideoPricing: map[string]any{"currency": "fixture-rmb-price"}, Pricing: &pricing.Table{}},
			{ModelKey: "movie", DisplayName: "Movie", Capability: "video", Protocol: model.ChannelInterfaceNewAPIChannel2, Available: true, CapabilityConfig: map[string]any{"version": 1, "video": map[string]any{"apiKey": "fixture-video-secret", "ratios": []string{"16:9"}}}},
			{ModelKey: "voice", DisplayName: "Voice", Capability: "audio", Protocol: model.ChannelInterfaceOpenAIAudio, Available: true, AudioOptions: &modelcatalog.AudioGenerationOptions{DefaultVoice: "fixture-voice", DefaultFormat: "mp3", Source: "fixture-private-address", Guidance: "fixture-guidance-secret", Voices: []modelcatalog.AudioVoiceOption{{ID: "fixture-voice", Name: "Fixture"}}}},
			{ModelKey: "disabled", Capability: "image", Protocol: model.ChannelInterfaceOpenAIImage, Available: false},
			{ModelKey: "wrong-protocol", Capability: "image", Protocol: model.ChannelInterfaceType("unsupported"), Available: true},
			{ModelKey: "bad-price", Capability: "image", Protocol: model.ChannelInterfaceOpenAIImage, Available: true},
			{ModelKey: "bad-video", Capability: "video", Protocol: model.ChannelInterfaceNewAPIChannel2, Available: true},
			{ModelKey: "bad-audio", Capability: "audio", Protocol: model.ChannelInterfaceOpenAIAudio, Available: true},
			{ModelKey: "unresolved", Capability: "image", Protocol: model.ChannelInterfaceOpenAIImage, Available: true},
			{ModelKey: "unpriced", Capability: "image", Protocol: model.ChannelInterfaceOpenAIImage, Available: true},
			{ModelKey: "movie", Capability: "image", Protocol: model.ChannelInterfaceOpenAIImage, Available: true},
			{ModelKey: "text", Capability: "text", Available: true},
		}},
		{ID: "other", Models: []modelcatalog.PublicChannelModel{{ModelKey: "picture", Capability: "image", Protocol: model.ChannelInterfaceOpenAIImage, Available: true}}},
	})
	domain := &catalogFixtureDomain{catalog: &catalog}
	generation := NewGeneration(db, catalogFixtureBinder{domain}, nil)
	result, err := generation.ModelCatalog(token, group.ID)
	if err != nil {
		t.Fatal(err)
	}
	if len(result.Models) != 3 || result.Models[0].ModelKey != "channel::picture" || result.Models[1].ModelKey != "channel::movie" || result.Models[2].ModelKey != "channel::voice" {
		t.Fatalf("unexpected catalog: %+v", result)
	}
	if result.Models[0].CapabilityConfig == nil || result.Models[0].CapabilityConfig.Image == nil || result.Models[0].CapabilityConfig.Image.MaxOutputs != 1 || result.Models[1].CapabilityConfig.Video == nil || result.Models[2].AudioOptions.DefaultVoice != "fixture-voice" {
		t.Fatalf("missing capability data: %+v", result)
	}
	encoded, err := json.Marshal(result)
	if err != nil {
		t.Fatal(err)
	}
	for _, forbidden := range []string{"fixture-config-secret", "fixture-nested-secret", "fixture-video-secret", "fixture-private-address", "fixture-guidance-secret", "fixture-rmb-price", "apiKey", "apiCost", "pricing", "videoPricing", "998877", "112233", "445566"} {
		if strings.Contains(string(encoded), forbidden) {
			t.Fatalf("private field %q in %s", forbidden, encoded)
		}
	}
}

func TestTeamModelCatalogAuthorizationAndFailures(t *testing.T) {
	service, db, group, owner := fixture(t)
	member, token := catalogViewer(t, service, group.ID, owner, "viewer")
	other, err := service.Create("owner", "Other")
	if err != nil {
		t.Fatal(err)
	}
	catalog := modelcatalog.NewCatalogResponse(modelcatalog.CatalogSourceSystem, nil, nil)
	domain := &catalogFixtureDomain{catalog: &catalog}
	generation := NewGeneration(db, catalogFixtureBinder{domain}, nil)
	for _, tc := range []struct {
		name, token, teamID string
		want                error
	}{
		{"missing", "", group.ID, ErrCredentials},
		{"foreign team", token, other.ID, ErrForbidden},
		{"missing team", token, "missing", ErrForbidden},
	} {
		t.Run(tc.name, func(t *testing.T) {
			if _, err := generation.ModelCatalog(tc.token, tc.teamID); !errors.Is(err, tc.want) {
				t.Fatalf("got %v, want %v", err, tc.want)
			}
			if domain.calls != 0 {
				t.Fatal("catalog read before authorization")
			}
		})
	}
	result, err := generation.ModelCatalog(token, group.ID)
	if err != nil || result.Models == nil || len(result.Models) != 0 {
		t.Fatalf("viewer empty catalog: %+v %v", result, err)
	}
	for _, role := range []string{RoleEditor, RoleAdmin} {
		if err := db.Model(&model.TeamMember{}).Where("id = ?", member.ID).Update("role", role).Error; err != nil {
			t.Fatal(err)
		}
		if _, err := generation.ModelCatalog(token, group.ID); err != nil {
			t.Fatalf("role %s rejected: %v", role, err)
		}
	}
	if err := db.Model(&model.TeamMember{}).Where("id = ?", member.ID).Update("role", "unknown").Error; err != nil {
		t.Fatal(err)
	}
	calls := domain.calls
	if _, err := generation.ModelCatalog(token, group.ID); !errors.Is(err, ErrForbidden) || domain.calls != calls {
		t.Fatalf("unknown role accepted: %v", err)
	}
	if err := db.Model(&model.TeamMember{}).Where("id = ?", member.ID).Update("role", RoleViewer).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Model(&model.TeamSession{}).Where("member_id = ?", member.ID).Update("expires_at", time.Now().UTC().Add(-time.Hour)).Error; err != nil {
		t.Fatal(err)
	}
	if _, err := generation.ModelCatalog(token, group.ID); !errors.Is(err, ErrCredentials) || domain.calls != calls {
		t.Fatalf("expired session accepted: %v", err)
	}
	if err := db.Model(&model.TeamSession{}).Where("member_id = ?", member.ID).Update("expires_at", time.Now().UTC().Add(time.Hour)).Error; err != nil {
		t.Fatal(err)
	}
	if err := service.UpdateMember(group.ID, member.ID, owner, RoleViewer, teamBool(false)); err != nil {
		t.Fatal(err)
	}
	if _, err := generation.ModelCatalog(token, group.ID); !errors.Is(err, ErrCredentials) || domain.calls != calls {
		t.Fatalf("disabled member accepted: %v", err)
	}
	second, token := catalogViewer(t, service, group.ID, owner, "viewer-two")
	domain.err = errors.New("fixture-catalog-error")
	if _, err := generation.ModelCatalog(token, group.ID); err == nil {
		t.Fatal("catalog failure became an empty success")
	}
	domain.err = nil
	domain.catalog = nil
	if _, err := generation.ModelCatalog(token, group.ID); err == nil {
		t.Fatal("nil catalog became an empty success")
	}
	frontend := modelcatalog.NewCatalogResponse(modelcatalog.CatalogSourceFrontend, []modelcatalog.PublicLogicalModel{{Code: "fixture", Capability: "image", Available: true}}, nil)
	domain.catalog = &frontend
	if result, err := generation.ModelCatalog(token, group.ID); err != nil || len(result.Models) != 0 {
		t.Fatalf("unbound logical model exposed: %+v %v", result, err)
	}
	domain.onRead = func() {
		if err := service.UpdateMember(group.ID, second.ID, owner, RoleViewer, teamBool(false)); err != nil {
			t.Fatal(err)
		}
	}
	if _, err := generation.ModelCatalog(token, group.ID); !errors.Is(err, ErrCredentials) {
		t.Fatalf("member deactivated during catalog read: %v", err)
	}
}

type catalogRejectTransport struct{ calls int }

func (transport *catalogRejectTransport) RoundTrip(*http.Request) (*http.Response, error) {
	transport.calls++
	return nil, errors.New("unexpected network request")
}

func TestTeamManagedVideoQuoteRequiresMatchingAudioDefault(t *testing.T) {
	version := "fixture-version"
	for _, tc := range []struct {
		name      string
		supported bool
		defaultOn bool
		requested string
		wantError bool
	}{
		{name: "explicit silent", supported: true, defaultOn: true, requested: "false"},
		{name: "fixed silent", requested: "false"},
		{name: "fixed sound priced", defaultOn: true, requested: "true"},
		{name: "fixed sound requested silent", defaultOn: true, requested: "false", wantError: true},
		{name: "fixed silent requested sound", requested: "true", wantError: true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			profile := modelcatalog.DefaultModelCapabilityConfigForModel("openai-videos", "fixture-video")
			profile.Video.GenerateAudio = modelcatalog.VideoBooleanConfig{Supported: tc.supported, Default: tc.defaultOn}
			raw, _ := json.Marshal(profile)
			var fields map[string]any
			if err := json.Unmarshal(raw, &fields); err != nil {
				t.Fatal(err)
			}
			item := modelcatalog.PublicChannelModel{ModelKey: "fixture-video", Capability: "video", Available: true, CapabilityConfig: fields, VideoCapabilitiesVersion: &version}
			projected, valid := projectCatalogModel("beeftv::fixture-video", item)
			if !valid || projected.VideoCapabilitiesVersion == nil || *projected.VideoCapabilitiesVersion != version || projected.CapabilityConfig.Video.GenerateAudio != profile.Video.GenerateAudio {
				t.Fatalf("projected video capability = %+v", projected)
			}
			catalog := modelcatalog.NewCatalogResponse(modelcatalog.CatalogSourceSystem, nil, []modelcatalog.PublicChannelCatalog{{ID: "beeftv", Models: []modelcatalog.PublicChannelModel{item}}})
			err := validateManagedVideoAudioQuote(&catalogFixtureDomain{catalog: &catalog}, "beeftv::fixture-video", tc.requested)
			if (err != nil) != tc.wantError {
				t.Fatalf("audio quote err = %v, want error %t", err, tc.wantError)
			}
		})
	}
}

func TestTeamModelCatalogFixedAudioRequiresQuotableAudio(t *testing.T) {
	version := "fixture-version"
	for _, tc := range []struct {
		name, audio                                                 string
		supported, defaultOn, allowAudio, referenceOnly, wantListed bool
	}{
		{name: "fixed sound unpriced", audio: "true", defaultOn: true},
		{name: "fixed sound priced", audio: "true", defaultOn: true, allowAudio: true, wantListed: true},
		{name: "fixed sound reference price", audio: "true", defaultOn: true, referenceOnly: true, wantListed: true},
		{name: "fixed silent", audio: "false", wantListed: true},
		{name: "selectable sound with silent pricing", audio: "false", supported: true, defaultOn: true, wantListed: true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			service, db, group, owner := fixture(t)
			_, token := catalogViewer(t, service, group.ID, owner, "viewer")
			rates := points.New(db)
			rate := points.Rate{ModelKey: "beeftv::fixture-video", Resolution: "720p", PointsPerSecond: 3, AllowGenerateAudio: tc.allowAudio}
			if tc.referenceOnly {
				rate.ReferenceRates = []points.VideoReferenceRate{{ReferenceImages: 1, GenerateAudio: true, PointsPerSecond: 5}}
			}
			if _, err := rates.Save(0, []points.Rate{rate}, "owner"); err != nil {
				t.Fatal(err)
			}
			profile := modelcatalog.DefaultModelCapabilityConfigForModel("openai-videos", "fixture-video")
			profile.Video.GenerateAudio = modelcatalog.VideoBooleanConfig{Supported: tc.supported, Default: tc.defaultOn}
			raw, _ := json.Marshal(profile)
			var fields map[string]any
			if err := json.Unmarshal(raw, &fields); err != nil {
				t.Fatal(err)
			}
			item := modelcatalog.PublicChannelModel{ModelKey: "fixture-video", Capability: "video", Available: true, CapabilityConfig: fields, VideoCapabilitiesVersion: &version}
			catalog := modelcatalog.NewCatalogResponse(modelcatalog.CatalogSourceSystem, nil, []modelcatalog.PublicChannelCatalog{{ID: "beeftv", Models: []modelcatalog.PublicChannelModel{item}}})
			generator := NewGeneration(db, catalogFixtureBinder{domain: &catalogFixtureDomain{catalog: &catalog}}, nil)
			result, err := generator.ModelCatalog(token, group.ID)
			if err != nil || (len(result.Models) == 1) != tc.wantListed {
				t.Fatalf("catalog = %+v, err = %v; want listed %t", result.Models, err, tc.wantListed)
			}
			target := points.Target{Kind: "video", ModelKey: rate.ModelKey, Parameters: map[string]string{"vquality": "720p", "seconds": "1", "size": "16:9", "generateAudio": tc.audio}}
			if tc.referenceOnly {
				target.ReferenceImages = 1
			}
			_, err = rates.Quote(target)
			if (err == nil) != tc.wantListed {
				t.Fatalf("audio=%s quote error = %v; want quotable %t", tc.audio, err, tc.wantListed)
			}
		})
	}
}

func TestTeamModelCatalogReferencePriceMustMatchVideoCapabilities(t *testing.T) {
	version := "fixture-version"
	for _, tc := range []struct {
		name                   string
		images, audios         int
		maxImages, maxAudios   int
		operationMaxImages     *int
		allowAudioOnly, listed bool
	}{
		{name: "supported image", images: 1, maxImages: 1, listed: true},
		{name: "too many images", images: 2, maxImages: 1},
		{name: "operation forbids image", images: 1, maxImages: 1, operationMaxImages: new(int)},
		{name: "audio only forbidden", audios: 1, maxAudios: 1},
		{name: "audio only supported", audios: 1, maxAudios: 1, allowAudioOnly: true, listed: true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			service, db, group, owner := fixture(t)
			_, token := catalogViewer(t, service, group.ID, owner, "viewer")
			rates := points.New(db)
			rate := points.Rate{ModelKey: "beeftv::fixture-video", Resolution: "720p", PointsPerSecond: 3, ReferenceRates: []points.VideoReferenceRate{{ReferenceImages: tc.images, ReferenceAudios: tc.audios, GenerateAudio: true, PointsPerSecond: 5}}}
			if _, err := rates.Save(0, []points.Rate{rate}, "owner"); err != nil {
				t.Fatal(err)
			}
			profile := modelcatalog.DefaultModelCapabilityConfigForModel("openai-videos", "fixture-video")
			profile.Video.GenerateAudio = modelcatalog.VideoBooleanConfig{Default: true}
			profile.Video.References.MaxImages, profile.Video.References.MaxAudios = tc.maxImages, tc.maxAudios
			profile.Video.Operations, profile.Video.DefaultOperation = []string{"reference_to_video"}, "reference_to_video"
			if tc.allowAudioOnly {
				profile.Video.Operations = append(profile.Video.Operations, "audio_to_video")
			}
			if tc.operationMaxImages != nil {
				profile.Video.OperationReferences = map[string]modelcatalog.VideoOperationReferences{"reference_to_video": {MaxImages: tc.operationMaxImages}}
			}
			raw, _ := json.Marshal(profile)
			var fields map[string]any
			if err := json.Unmarshal(raw, &fields); err != nil {
				t.Fatal(err)
			}
			item := modelcatalog.PublicChannelModel{ModelKey: "fixture-video", Capability: "video", Available: true, CapabilityConfig: fields, VideoCapabilitiesVersion: &version}
			catalog := modelcatalog.NewCatalogResponse(modelcatalog.CatalogSourceSystem, nil, []modelcatalog.PublicChannelCatalog{{ID: "beeftv", Models: []modelcatalog.PublicChannelModel{item}}})
			result, err := NewGeneration(db, catalogFixtureBinder{domain: &catalogFixtureDomain{catalog: &catalog}}, nil).ModelCatalog(token, group.ID)
			if err != nil || (len(result.Models) == 1) != tc.listed {
				t.Fatalf("catalog = %+v, err = %v; want listed %t", result, err, tc.listed)
			}
			if _, err := rates.Quote(points.Target{Kind: "video", ModelKey: rate.ModelKey, ReferenceImages: tc.images, ReferenceAudios: tc.audios, Parameters: map[string]string{"vquality": "720p", "seconds": "1", "size": "16:9", "generateAudio": "true"}}); err != nil {
				t.Fatalf("fixture reference price should be quotable: %v", err)
			}
		})
	}
}

func TestTeamModelCatalogFlatPriceRequiresSupportedReferences(t *testing.T) {
	version := "fixture-version"
	minimum := 2
	for _, tc := range []struct {
		name       string
		allowImage bool
		listed     bool
	}{
		{name: "missing required reference price"},
		{name: "priced required references", allowImage: true, listed: true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			service, db, group, owner := fixture(t)
			_, token := catalogViewer(t, service, group.ID, owner, "viewer")
			rates := points.New(db)
			if _, err := rates.Save(0, []points.Rate{{ModelKey: "beeftv::fixture-video", Resolution: "720p", PointsPerSecond: 3, AllowImageReferences: tc.allowImage}}, "owner"); err != nil {
				t.Fatal(err)
			}
			profile := modelcatalog.DefaultModelCapabilityConfigForModel("openai-videos", "fixture-video")
			profile.Video.GenerateAudio = modelcatalog.VideoBooleanConfig{}
			profile.Video.References.MaxImages = 2
			profile.Video.Operations, profile.Video.DefaultOperation = []string{"image_to_video"}, "image_to_video"
			profile.Video.OperationReferences = map[string]modelcatalog.VideoOperationReferences{"image_to_video": {MinImages: &minimum}}
			raw, _ := json.Marshal(profile)
			var fields map[string]any
			if err := json.Unmarshal(raw, &fields); err != nil {
				t.Fatal(err)
			}
			item := modelcatalog.PublicChannelModel{ModelKey: "fixture-video", Capability: "video", Available: true, CapabilityConfig: fields, VideoCapabilitiesVersion: &version}
			catalog := modelcatalog.NewCatalogResponse(modelcatalog.CatalogSourceSystem, nil, []modelcatalog.PublicChannelCatalog{{ID: "beeftv", Models: []modelcatalog.PublicChannelModel{item}}})
			result, err := NewGeneration(db, catalogFixtureBinder{domain: &catalogFixtureDomain{catalog: &catalog}}, nil).ModelCatalog(token, group.ID)
			if err != nil || (len(result.Models) == 1) != tc.listed {
				t.Fatalf("catalog = %+v, err = %v; want listed %t", result, err, tc.listed)
			}
		})
	}
}

func TestTeamModelCatalogUsesSyntheticLocalProjection(t *testing.T) {
	transport := &catalogRejectTransport{}
	previous := http.DefaultClient.Transport
	http.DefaultClient.Transport = transport
	t.Cleanup(func() { http.DefaultClient.Transport = previous })
	service, db, group, owner := fixture(t)
	_, token := catalogViewer(t, service, group.ID, owner, "viewer")
	if _, err := points.New(db).SaveImageRates(0, []points.ImageRate{{ModelKey: "fixture::picture", Size: "1024x1024", Quality: "medium", PointsPerImage: 3}}, "fixture-owner"); err != nil {
		t.Fatal(err)
	}
	local := app.NewLocal(repository.New(db), t.TempDir())
	t.Cleanup(func() { _ = local.Close() })
	snapshot := `{"channels":[{"id":"fixture","enabled":true,"baseUrl":"https://fixture.invalid/api","apiKey":"fixture-key-sentinel","headers":[{"name":"Authorization","value":"fixture-header-sentinel"}],"models":["picture","unpriced"],"modelProfiles":[{"model":"picture","displayName":"Fixture Picture","capability":"image","protocol":"openai-image"},{"model":"unpriced","capability":"image","protocol":"openai-image"}]}]}`
	if err := local.SaveLocalModelConfig([]byte(snapshot)); err != nil {
		t.Fatal(err)
	}
	result, err := NewGeneration(db, local, nil).ModelCatalog(token, group.ID)
	if err != nil || len(result.Models) != 1 || result.Models[0].ModelKey != "fixture::picture" || result.Models[0].DisplayName != "Fixture Picture" || result.Models[0].CapabilityConfig == nil {
		t.Fatalf("local projection: %+v %v", result, err)
	}
	encoded, _ := json.Marshal(result)
	for _, private := range []string{"fixture.invalid", "fixture-key-sentinel", "fixture-header-sentinel", "Authorization", "apiKey", "baseUrl"} {
		if strings.Contains(string(encoded), private) {
			t.Fatalf("local projection contains %s", private)
		}
	}
	if transport.calls != 0 {
		t.Fatalf("unexpected external requests: %d", transport.calls)
	}
}
