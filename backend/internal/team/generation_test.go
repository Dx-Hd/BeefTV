package team

import (
	"encoding/json"
	"errors"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/referencestorage"
	"infinite-canvas/backend/internal/repository"
)

func TestTeamImageReferencesRequireOwnedReadyResources(t *testing.T) {
	_, db, group, _ := fixture(t)
	for _, id := range []string{"one", "two"} {
		if err := db.Create(&model.Resource{ID: id, UserID: group.ID, Kind: "image", Status: model.ResourceStatusReady, MimeType: "image/png"}).Error; err != nil {
			t.Fatal(err)
		}
	}
	document := map[string]any{
		"nodes": []any{
			map[string]any{"id": "image-one", "type": "image", "metadata": map[string]any{"storageKey": "resource:one"}},
			map[string]any{"id": "image-two", "type": "image", "metadata": map[string]any{"storageKey": "resource:two"}},
		},
		"connections": []any{
			map[string]any{"fromNodeId": "image-two", "toNodeId": "video"},
			map[string]any{"fromNodeId": "image-one", "toNodeId": "video"},
		},
	}
	imagePrice := points.Quote{AllowImageReferences: true}
	ordered, err := orderedMediaReferences(db, group.ID, document, "video", []string{"image-one", "image-two"}, imagePrice)
	if err != nil || len(ordered) != 2 || ordered[0] != "image-two" || ordered[1] != "image-one" {
		t.Fatalf("reference order: %v %v", ordered, err)
	}
	if _, err := orderedMediaReferences(db, "other-team", document, "video", []string{"image-one"}, imagePrice); !errors.Is(err, ErrGenerationMode) {
		t.Fatalf("foreign team referenced image: %v", err)
	}
	if _, err := orderedMediaReferences(db, group.ID, document, "video", []string{"missing"}, imagePrice); !errors.Is(err, ErrGenerationMode) {
		t.Fatalf("unconnected image accepted: %v", err)
	}
	if err := db.Model(&model.Resource{}).Where("id = ?", "one").Update("status", model.ResourceStatusPending).Error; err != nil {
		t.Fatal(err)
	}
	if _, err := orderedMediaReferences(db, group.ID, document, "video", []string{"image-one"}, imagePrice); !errors.Is(err, ErrGenerationMode) {
		t.Fatalf("unfinished image accepted: %v", err)
	}
}

func TestTeamVideoAndAudioReferencesRequirePricingAndOwnership(t *testing.T) {
	_, db, group, _ := fixture(t)
	for _, resource := range []model.Resource{
		{ID: "image", UserID: group.ID, Kind: "image", Status: model.ResourceStatusReady, MimeType: "image/png"},
		{ID: "video", UserID: group.ID, Kind: "video", Status: model.ResourceStatusReady, MimeType: "video/mp4"},
		{ID: "audio", UserID: group.ID, Kind: "audio", Status: model.ResourceStatusReady, MimeType: "audio/wav"},
	} {
		if err := db.Create(&resource).Error; err != nil {
			t.Fatal(err)
		}
	}
	document := map[string]any{
		"nodes": []any{
			map[string]any{"id": "i", "type": "image", "metadata": map[string]any{"storageKey": "resource:image"}},
			map[string]any{"id": "v", "type": "video", "metadata": map[string]any{"storageKey": "resource:video"}},
			map[string]any{"id": "a", "type": "audio", "metadata": map[string]any{"storageKey": "resource:audio"}},
		},
		"connections": []any{
			map[string]any{"fromNodeId": "a", "toNodeId": "target"},
			map[string]any{"fromNodeId": "v", "toNodeId": "target"},
			map[string]any{"fromNodeId": "i", "toNodeId": "target"},
		},
	}
	all := points.Quote{AllowImageReferences: true, AllowVideoReferences: true, AllowAudioReferences: true}
	ordered, err := orderedMediaReferences(db, group.ID, document, "target", []string{"i", "v", "a"}, all)
	if err != nil || strings.Join(ordered, ",") != "a,v,i" {
		t.Fatalf("mixed reference order: %v %v", ordered, err)
	}
	for _, item := range []struct {
		id    string
		price points.Quote
		want  error
	}{
		{"i", points.Quote{}, ErrGenerationImages},
		{"v", points.Quote{}, ErrGenerationVideos},
		{"a", points.Quote{}, ErrGenerationAudios},
	} {
		if _, err := orderedMediaReferences(db, group.ID, document, "target", []string{item.id}, item.price); !errors.Is(err, item.want) {
			t.Fatalf("unpriced %s accepted: %v", item.id, err)
		}
	}
	if _, err := orderedMediaReferences(db, "other-team", document, "target", []string{"v"}, all); !errors.Is(err, ErrGenerationMode) {
		t.Fatalf("foreign video accepted: %v", err)
	}
	if err := db.Model(&model.Resource{}).Where("id = ?", "audio").Update("status", model.ResourceStatusPending).Error; err != nil {
		t.Fatal(err)
	}
	if _, err := orderedMediaReferences(db, group.ID, document, "target", []string{"a"}, all); !errors.Is(err, ErrGenerationMode) {
		t.Fatalf("unfinished audio accepted: %v", err)
	}
}

func TestTeamGenerationQuotesMixedReferencesOnlyWhenPriced(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	storage := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		t.Error("unexpected storage request")
		w.WriteHeader(http.StatusInternalServerError)
	}))
	t.Cleanup(storage.Close)
	s, db, group, owner := fixture(t)
	_, invitation, err := s.Invite(group.ID, owner, RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, token, err := s.Join(invitation, "mixed-editor", "编辑", "a-secure-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	dir := t.TempDir()
	if _, err := referencestorage.Save(dir, referencestorage.Config{Enabled: true, Endpoint: storage.URL, Bucket: "fixture", Region: "auto", AccessKeyID: "fixture", SecretAccessKey: "fixture", PublicBaseURL: storage.URL}); err != nil {
		t.Fatal(err)
	}
	appService := app.NewLocal(repository.New(db), dir)
	t.Cleanup(func() { _ = appService.Close() })
	if err := appService.SaveLocalModelConfig([]byte(`{"videoModel":"fixture::video","channels":[{"id":"fixture","enabled":true,"baseUrl":"https://example.invalid/v1","apiKey":"test-only","models":["video"],"modelProfiles":[{"model":"video","capability":"video","protocol":"newapi-channel-2"}]}]}`)); err != nil {
		t.Fatal(err)
	}
	for _, resource := range []model.Resource{
		{ID: "mixed-image", UserID: group.ID, Kind: "image", Status: model.ResourceStatusReady, MimeType: "image/png"},
		{ID: "mixed-video", UserID: group.ID, Kind: "video", Status: model.ResourceStatusReady, MimeType: "video/mp4"},
		{ID: "mixed-audio", UserID: group.ID, Kind: "audio", Status: model.ResourceStatusReady, MimeType: "audio/wav"},
	} {
		if err := db.Create(&resource).Error; err != nil {
			t.Fatal(err)
		}
	}
	workspace := NewCanvasWorkspace(db, appService.CanvasService(), appService.ResourceService(), appService)
	for _, item := range []struct{ id, kind, mime string }{
		{"mixed-image", "image", "image/png"}, {"mixed-video", "video", "video/mp4"}, {"mixed-audio", "audio", "audio/wav"},
	} {
		raw, _ := json.Marshal(map[string]any{"id": "asset-" + item.id, "kind": item.kind, "title": item.id, "coverUrl": "", "tags": []string{}, "data": map[string]any{"storageKey": "resource:" + item.id, "width": 1, "height": 1, "bytes": 1, "mimeType": item.mime}})
		if _, err := workspace.CreateAsset(token, raw); err != nil {
			t.Fatal(err)
		}
	}
	document := json.RawMessage(`{"id":"mixed-canvas","revision":0,"title":"参考素材","nodes":[{"id":"i","type":"image","metadata":{"status":"success","assetId":"asset-mixed-image","storageKey":"resource:mixed-image"}},{"id":"v","type":"video","metadata":{"status":"success","assetId":"asset-mixed-video","storageKey":"resource:mixed-video"}},{"id":"a","type":"audio","metadata":{"status":"success","assetId":"asset-mixed-audio","storageKey":"resource:mixed-audio"}},{"id":"target","type":"video","metadata":{"model":"fixture::video","prompt":"场景","seconds":"15","vquality":"720p","generateAudio":false}}],"connections":[{"id":"i-edge","fromNodeId":"i","toNodeId":"target"},{"id":"v-edge","fromNodeId":"v","toNodeId":"target"},{"id":"a-edge","fromNodeId":"a","toNodeId":"target"}]}`)
	if _, err := workspace.CreateCanvas(token, document); err != nil {
		t.Fatal(err)
	}
	pricing := points.New(db)
	rate := points.Rate{ModelKey: "fixture::video", Resolution: "720p", PointsPerSecond: 27, APICostMicros: 550000}
	generation := NewGeneration(db, appService, appService.TaskService())
	for index, item := range []struct {
		price points.Rate
		want  error
	}{
		{rate, ErrGenerationImages},
		{func() points.Rate { value := rate; value.AllowImageReferences = true; return value }(), ErrGenerationVideos},
		{func() points.Rate {
			value := rate
			value.AllowImageReferences = true
			value.AllowVideoReferences = true
			return value
		}(), ErrGenerationAudios},
	} {
		if _, err := pricing.Save(int64(index), []points.Rate{item.price}, "owner"); err != nil {
			t.Fatal(err)
		}
		if _, err := generation.Quote(token, "mixed-canvas", "target"); !errors.Is(err, item.want) {
			t.Fatalf("unpriced reference accepted: got %v, want %v", err, item.want)
		}
	}
	rate.AllowImageReferences, rate.AllowVideoReferences, rate.AllowAudioReferences = true, true, true
	if _, err := pricing.Save(3, []points.Rate{rate}, "owner"); err != nil {
		t.Fatal(err)
	}
	quote, err := generation.Quote(token, "mixed-canvas", "target")
	if err != nil || quote.Pricing.Points != 405 {
		t.Fatalf("mixed reference quote: %+v %v", quote, err)
	}
	if _, _, err := s.GrantPoints(group.ID, owner, "mixed-fund", 500, ""); err != nil {
		t.Fatal(err)
	}
	request := GenerationRequest{OperationID: "mixed-submit", CanvasID: quote.CanvasID, NodeID: quote.NodeID, CanvasRevision: quote.CanvasRevision, ConfigRevision: quote.ConfigRevision, RateRevision: quote.Pricing.RateRevision}
	charge, _, err := generation.Submit(token, request)
	if err != nil {
		t.Fatal(err)
	}
	var task model.Task
	if err := db.First(&task, "id = ?", charge.TaskID).Error; err != nil {
		t.Fatal(err)
	}
	var admitted struct {
		Images []json.RawMessage `json:"referenceImages"`
		Videos []json.RawMessage `json:"referenceVideos"`
		Audios []json.RawMessage `json:"referenceAudios"`
	}
	if err := json.Unmarshal([]byte(task.InputJSON), &admitted); err != nil || len(admitted.Images) != 1 || len(admitted.Videos) != 1 || len(admitted.Audios) != 1 {
		t.Fatalf("mixed references were not admitted: %+v %v", admitted, err)
	}
	rate.AllowGenerateAudio = true
	if _, err := pricing.Save(4, []points.Rate{rate}, "owner"); err != nil {
		t.Fatal(err)
	}
	soundDocument := strings.ReplaceAll(string(document), `"id":"mixed-canvas"`, `"id":"sound-reference-canvas"`)
	soundDocument = strings.ReplaceAll(soundDocument, `"generateAudio":false`, `"generateAudio":true`)
	if _, err := workspace.CreateCanvas(token, json.RawMessage(soundDocument)); err != nil {
		t.Fatal(err)
	}
	if quote, err := generation.Quote(token, "sound-reference-canvas", "target"); err != nil || quote.Pricing.Points != 405 {
		t.Fatalf("sound with references did not use the per-second rate: %+v %v", quote, err)
	}
	rate.ReferenceRates = []points.VideoReferenceRate{{ReferenceImages: 1, ReferenceVideos: 1, ReferenceAudios: 1, GenerateAudio: true, PointsPerSecond: 41, APICostMicros: 830000}}
	if _, err := pricing.Save(5, []points.Rate{rate}, "owner"); err != nil {
		t.Fatal(err)
	}
	quote, err = generation.Quote(token, "sound-reference-canvas", "target")
	if err != nil || quote.Pricing.Points != 615 || quote.Pricing.MediaReferenceSnapshot == "" {
		t.Fatalf("priced sound with references was blocked: %+v %v", quote, err)
	}
	if _, _, err := s.GrantPoints(group.ID, owner, "mixed-sound-fund", 1000, ""); err != nil {
		t.Fatal(err)
	}
	request = GenerationRequest{OperationID: "mixed-sound-submit", CanvasID: quote.CanvasID, NodeID: quote.NodeID, CanvasRevision: quote.CanvasRevision, ConfigRevision: quote.ConfigRevision, RateRevision: quote.Pricing.RateRevision}
	charge, replayed, err := generation.Submit(token, request)
	if err != nil || replayed || charge.Points != 615 || !charge.GenerateAudio || charge.MediaReferenceSnapshot != quote.Pricing.MediaReferenceSnapshot {
		t.Fatalf("priced sound reference admission: %+v %t %v", charge, replayed, err)
	}
	if receipt, replayed, err := generation.Submit(token, request); err != nil || !replayed || receipt.ID != charge.ID {
		t.Fatalf("sound reference replay: %+v %t %v", receipt, replayed, err)
	}
}

func TestTeamGenerationReservationIsAtomicAndIdempotent(t *testing.T) {
	s, db, group, owner := fixture(t)
	_, invite, err := s.Invite(group.ID, owner, RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	member, token, err := s.Join(invite, "generation-editor", "编辑", "a-secure-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	appService := app.NewLocal(repository.New(db), t.TempDir())
	t.Cleanup(func() { _ = appService.Close() })
	if err := appService.SaveLocalModelConfig([]byte(`{"videoModel":"test::video","channels":[{"id":"test","enabled":true,"baseUrl":"https://example.invalid/v1","apiKey":"test-only","models":["video"],"modelProfiles":[{"model":"video","capability":"video","protocol":"newapi-channel-2"}]}]}`)); err != nil {
		t.Fatal(err)
	}
	workspace := NewCanvasWorkspace(db, appService.CanvasService(), appService.ResourceService(), appService)
	canvas := json.RawMessage(`{"id":"generation-canvas","revision":0,"title":"视频","nodes":[{"id":"video-1","type":"video","title":"片段","metadata":{"model":"test::video","prompt":"a quiet scene","seconds":"15","vquality":"720p","generateAudio":false}}],"connections":[]}`)
	if _, err := workspace.CreateCanvas(token, canvas); err != nil {
		t.Fatal(err)
	}
	pricing := points.New(db)
	if _, err := pricing.Save(0, []points.Rate{{ModelKey: "test::video", Resolution: "720p", PointsPerSecond: 27, APICostMicros: 550000}}, "owner"); err != nil {
		t.Fatal(err)
	}
	generation := NewGeneration(db, appService, appService.TaskService())
	quote, err := generation.Quote(token, "generation-canvas", "video-1")
	if err != nil || quote.Pricing.Points != 405 || quote.Pricing.APICostMicros != 8250000 {
		t.Fatalf("quote: %+v %v", quote, err)
	}
	request := GenerationRequest{OperationID: "video-operation", CanvasID: quote.CanvasID, NodeID: quote.NodeID, CanvasRevision: quote.CanvasRevision, ConfigRevision: quote.ConfigRevision, RateRevision: quote.Pricing.RateRevision}
	stale := request
	stale.CanvasRevision++
	if _, _, err := generation.Submit(token, stale); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("stale canvas accepted: %v", err)
	}
	stale = request
	stale.ConfigRevision++
	if _, _, err := generation.Submit(token, stale); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("stale model configuration accepted: %v", err)
	}
	stale = request
	stale.RateRevision++
	if _, _, err := generation.Submit(token, stale); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("stale rate accepted: %v", err)
	}
	_, viewerInvite, err := s.Invite(group.ID, owner, RoleViewer, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, viewer, err := s.Join(viewerInvite, "viewer", "查看", "a-secure-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := generation.Quote(viewer, request.CanvasID, request.NodeID); !errors.Is(err, ErrForbidden) {
		t.Fatalf("viewer could request a generation: %v", err)
	}
	if _, _, err := generation.Submit(token, request); !errors.Is(err, ErrGenerationFunds) {
		t.Fatalf("insufficient points: %v", err)
	}
	if _, _, err := s.GrantPoints(group.ID, owner, "fund", 500, ""); err != nil {
		t.Fatal(err)
	}
	limit := int64(404)
	if err := s.SetMemberPointLimit(group.ID, member.ID, owner, &limit, 0); err != nil {
		t.Fatal(err)
	}
	if _, _, err := generation.Submit(token, request); !errors.Is(err, ErrGenerationQuota) {
		t.Fatalf("member limit did not reject generation: %v", err)
	}
	limit = 405
	if err := s.SetMemberPointLimit(group.ID, member.ID, owner, &limit, 1); err != nil {
		t.Fatal(err)
	}
	if err := db.Exec("CREATE TRIGGER fail_team_charge BEFORE INSERT ON dxtv_team_generation_charges BEGIN SELECT RAISE(ABORT, 'fixture failure'); END").Error; err != nil {
		t.Fatal(err)
	}
	if _, _, err := generation.Submit(token, request); err == nil {
		t.Fatal("injected accounting failure succeeded")
	}
	var count int64
	if err := db.Model(&model.Task{}).Where("user_id = ?", group.ID).Count(&count).Error; err != nil || count != 0 {
		t.Fatalf("failed reservation created tasks: %d %v", count, err)
	}
	account, err := s.PointAccount(group.ID, owner)
	if err != nil || account.Account.Balance != 500 {
		t.Fatalf("failed reservation changed balance: %+v %v", account, err)
	}
	if err := db.Exec("DROP TRIGGER fail_team_charge").Error; err != nil {
		t.Fatal(err)
	}
	type submission struct {
		charge model.TeamGenerationCharge
		replay bool
		err    error
	}
	results := make(chan submission, 2)
	var starts sync.WaitGroup
	starts.Add(1)
	for range 2 {
		go func() {
			starts.Wait()
			value, replay, submitErr := generation.Submit(token, request)
			results <- submission{value, replay, submitErr}
		}()
	}
	starts.Done()
	first, second := <-results, <-results
	if first.err != nil && second.err != nil {
		t.Fatalf("both concurrent submissions failed: %v, %v", first.err, second.err)
	}
	charge := first.charge
	if first.err != nil {
		charge = second.charge
	}
	if charge.Points != 405 || charge.APICostMicros != 8250000 || charge.MemberID != member.ID || charge.TaskID == "" {
		t.Fatalf("submit: %+v", charge)
	}
	if first.err == nil && second.err == nil && first.charge.ID != second.charge.ID {
		t.Fatalf("concurrent requests produced different charges: %+v %+v", first.charge, second.charge)
	}
	copy, replayed, err := generation.Submit(token, request)
	if err != nil || !replayed || copy.ID != charge.ID || copy.TaskID != charge.TaskID {
		t.Fatalf("replay: %+v replayed=%v err=%v", copy, replayed, err)
	}
	changed := request
	changed.NodeID = "other"
	if _, _, err := generation.Submit(token, changed); !errors.Is(err, ErrPointOperationConflict) {
		t.Fatalf("changed operation replay: %v", err)
	}
	account, err = s.PointAccount(group.ID, owner)
	if err != nil || account.Account.Balance != 95 {
		t.Fatalf("balance: %+v %v", account, err)
	}
	if err := db.Model(&model.Task{}).Where("user_id = ?", group.ID).Count(&count).Error; err != nil || count != 1 {
		t.Fatalf("task count: %d %v", count, err)
	}
	var stored model.Task
	if err := db.First(&stored, "id = ?", charge.TaskID).Error; err != nil {
		t.Fatal(err)
	}
	var admitted struct {
		Config struct {
			Model         string `json:"model"`
			Quality       string `json:"vquality"`
			Seconds       string `json:"videoSeconds"`
			GenerateAudio string `json:"videoGenerateAudio"`
		} `json:"config"`
	}
	if err := json.Unmarshal([]byte(stored.InputJSON), &admitted); err != nil || admitted.Config.Model != "video" || admitted.Config.Quality != "720p" || admitted.Config.Seconds != "15" || admitted.Config.GenerateAudio != "false" {
		t.Fatalf("admitted generation does not match quoted inputs: %+v %v", admitted.Config, err)
	}
	public, _ := json.Marshal(charge)
	if strings.Contains(string(public), "8250000") || strings.Contains(string(public), "apiCost") || strings.Contains(string(public), "video-operation") {
		t.Fatalf("charge exposed private data: %s", public)
	}
	costs, err := s.GenerationCosts(group.ID, owner, 0)
	if err != nil || len(costs) != 1 || costs[0].APICostMicros == nil || *costs[0].APICostMicros != 8250000 || costs[0].APICostMicrosPerSec == nil || *costs[0].APICostMicrosPerSec != 550000 {
		t.Fatalf("owner cost snapshot: %+v %v", costs, err)
	}
	if _, err := s.GenerationCosts(group.ID, Principal{MemberID: member.ID}, 0); !errors.Is(err, ErrForbidden) {
		t.Fatalf("member could read API costs: %v", err)
	}
}

func TestConcurrentGenerationsRespectMemberPointLimit(t *testing.T) {
	s, db, group, owner := fixture(t)
	_, invite, err := s.Invite(group.ID, owner, RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	member, token, err := s.Join(invite, "limited-editor", "编辑", "a-secure-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	appService := app.NewLocal(repository.New(db), t.TempDir())
	t.Cleanup(func() { _ = appService.Close() })
	if err := appService.SaveLocalModelConfig([]byte(`{"videoModel":"test::video","channels":[{"id":"test","enabled":true,"baseUrl":"https://example.invalid/v1","apiKey":"test-only","models":["video"],"modelProfiles":[{"model":"video","capability":"video","protocol":"newapi-channel-2"}]}]}`)); err != nil {
		t.Fatal(err)
	}
	workspace := NewCanvasWorkspace(db, appService.CanvasService(), appService.ResourceService(), appService)
	for _, id := range []string{"quota-one", "quota-two"} {
		content, _ := json.Marshal(map[string]any{"id": id, "revision": 0, "title": "视频", "nodes": []any{map[string]any{"id": "video", "type": "video", "metadata": map[string]any{"model": "test::video", "prompt": "scene", "seconds": "15", "vquality": "720p", "generateAudio": false}}}, "connections": []any{}})
		if _, err := workspace.CreateCanvas(token, content); err != nil {
			t.Fatal(err)
		}
	}
	if _, err := points.New(db).Save(0, []points.Rate{{ModelKey: "test::video", Resolution: "720p", PointsPerSecond: 27, APICostMicros: 550000}}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, _, err := s.GrantPoints(group.ID, owner, "fund-limit", 1000, ""); err != nil {
		t.Fatal(err)
	}
	limit := int64(405)
	if err := s.SetMemberPointLimit(group.ID, member.ID, owner, &limit, 0); err != nil {
		t.Fatal(err)
	}
	generation := NewGeneration(db, appService, appService.TaskService())
	requests := make([]GenerationRequest, 0, 2)
	for _, id := range []string{"quota-one", "quota-two"} {
		quote, err := generation.Quote(token, id, "video")
		if err != nil {
			t.Fatal(err)
		}
		requests = append(requests, GenerationRequest{OperationID: id, CanvasID: id, NodeID: "video", CanvasRevision: quote.CanvasRevision, ConfigRevision: quote.ConfigRevision, RateRevision: quote.Pricing.RateRevision})
	}
	results := make(chan error, 2)
	var start sync.WaitGroup
	start.Add(1)
	for _, request := range requests {
		go func(request GenerationRequest) {
			start.Wait()
			_, _, err := generation.Submit(token, request)
			results <- err
		}(request)
	}
	start.Done()
	var admitted, rejected int
	for range requests {
		err := <-results
		if err == nil {
			admitted++
		} else if errors.Is(err, ErrGenerationQuota) {
			rejected++
		} else {
			t.Fatal(err)
		}
	}
	if admitted != 1 || rejected != 1 {
		t.Fatalf("admitted=%d rejected=%d", admitted, rejected)
	}
	var account model.TeamPointAccount
	if err := db.First(&account, "team_id = ?", group.ID).Error; err != nil || account.Balance != 595 {
		t.Fatalf("balance after concurrent generation: %+v %v", account, err)
	}
	var charges int64
	if err := db.Model(&model.TeamGenerationCharge{}).Where("team_id = ?", group.ID).Count(&charges).Error; err != nil || charges != 1 {
		t.Fatalf("charge count=%d err=%v", charges, err)
	}
}
