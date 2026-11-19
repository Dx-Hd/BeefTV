package team

import (
	"bytes"
	"encoding/json"
	"reflect"
	"strings"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/modelcatalog"
	"infinite-canvas/backend/internal/operations"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

type characterVideoBinder struct {
	local   *app.Service
	catalog *modelcatalog.CatalogResponse
}

func (b characterVideoBinder) BindDomain(tx *gorm.DB) operations.Domain {
	return &catalogFixtureDomain{Domain: b.local.BindDomain(tx), catalog: b.catalog}
}
func (b characterVideoBinder) TeamTextDomainBinder() operations.DomainBinder {
	return b.local.TeamTextDomainBinder()
}

type characterVideoFixture struct {
	db       *gorm.DB
	local    *app.Service
	g        *Generation
	member   model.TeamMember
	token    string
	group    model.Team
	document map[string]any
	profile  *modelcatalog.ModelCapabilityConfig
	catalog  *modelcatalog.CatalogResponse
	media    map[string]*model.Resource
	bytes    map[string][]byte
}

func newCharacterVideoFixture(t *testing.T) *characterVideoFixture {
	t.Helper()
	members, db, group, owner := fixture(t)
	_, invite, err := members.Invite(group.ID, owner, RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	member, token, err := members.Join(invite, "video-character-editor", "fixture", "fixture-password")
	if err != nil {
		t.Fatal(err)
	}
	local := app.NewLocal(repository.New(db), t.TempDir())
	t.Cleanup(func() { _ = local.Close() })
	f := &characterVideoFixture{db: db, local: local, member: member, token: token, group: group, media: map[string]*model.Resource{}, bytes: map[string][]byte{}}
	for index, name := range []string{"plain", "a", "a-side", "b", "b-side"} {
		f.bytes[name] = artCritiqueTestPNG(t, uint8(20+index*20))
	}
	f.bytes["clip"] = []byte("\x00\x00\x00\x18ftypmp42\x00\x00\x00\x00mp42isom")
	f.bytes["voice"] = []byte("ID3\x04\x00\x00\x00\x00\x00\x00")
	for name, data := range f.bytes {
		kind, suffix := "image", ".png"
		if name == "clip" {
			kind, suffix = "video", ".mp4"
		}
		if name == "voice" {
			kind, suffix = "audio", ".mp3"
		}
		item, err := local.ResourceService().UploadLocalFile(group.ID, name+suffix, int64(len(data)), kind, 2, 2, 1000, bytes.NewReader(data))
		if err != nil {
			t.Fatal(err)
		}
		f.media[name] = item
	}
	for _, row := range []any{
		&model.Asset{ID: "char-a", UserID: group.ID, Title: "林默", Kind: "entity", Category: model.AssetCategoryCharacter, PrimaryVersionID: "a1"},
		&model.Asset{ID: "char-b", UserID: group.ID, Title: "沈青", Kind: "entity", Category: model.AssetCategoryCharacter, PrimaryVersionID: "b1"},
		&model.AssetVersion{ID: "a1", AssetID: "char-a", Version: 1, DefinitionJSON: `{"role":"角色甲"}`},
		&model.AssetVersion{ID: "b1", AssetID: "char-b", Version: 1, DefinitionJSON: `{"role":"角色乙"}`},
		&model.AssetRepresentation{ID: "a-primary", TaskID: "a-primary-task", AssetVersionID: "a1", ResourceID: f.media["a"].ID, Role: "primary", MediaType: "image"},
		&model.AssetRepresentation{ID: "a-side", TaskID: "a-side-task", AssetVersionID: "a1", ResourceID: f.media["a-side"].ID, Role: "side", MediaType: "image"},
		&model.AssetRepresentation{ID: "b-primary", TaskID: "b-primary-task", AssetVersionID: "b1", ResourceID: f.media["b"].ID, Role: "primary", MediaType: "image"},
		&model.AssetRepresentation{ID: "b-side", TaskID: "b-side-task", AssetVersionID: "b1", ResourceID: f.media["b-side"].ID, Role: "side", MediaType: "image"},
		&model.VoiceProfile{ID: "shared-voice", UserID: group.ID, Status: "active", SampleResourceID: f.media["voice"].ID},
		&model.CharacterVoiceBinding{ID: "voice-a", AssetVersionID: "a1", VoiceProfileID: "shared-voice"},
		&model.CharacterVoiceBinding{ID: "voice-b", AssetVersionID: "b1", VoiceProfileID: "shared-voice"},
	} {
		if err := db.Create(row).Error; err != nil {
			t.Fatal(err)
		}
	}
	f.document = map[string]any{"id": "canvas", "revision": 1, "nodes": []any{
		map[string]any{"id": "role-a", "type": "text", "metadata": map[string]any{"workflowKind": "character", "characterAssetId": "char-a"}},
		map[string]any{"id": "plain-node", "type": "image", "metadata": map[string]any{"storageKey": "resource:" + f.media["plain"].ID}},
		map[string]any{"id": "voice-node", "type": "audio", "metadata": map[string]any{"storageKey": "resource:" + f.media["voice"].ID}},
		map[string]any{"id": "clip-node", "type": "video", "metadata": map[string]any{"storageKey": "resource:" + f.media["clip"].ID}},
		map[string]any{"id": "role-b", "type": "text", "metadata": map[string]any{"workflowKind": "character", "characterAssetId": "char-b"}},
		map[string]any{"id": "target", "type": "video", "metadata": map[string]any{"model": "beeftv::fixture-video", "prompt": "@[node:role-a] 和 @角色2 看 @视频1，听 @音频1 与 @图片1", "size": "16:9", "seconds": "5", "vquality": "720p", "generateAudio": "false", "count": "1", "videoEditOperation": "reference_to_video", "videoReferenceOrder": []any{"clip-node", "voice-node", "role-b", "plain-node", "role-a"}, "taskId": "task", "taskClientOperationId": "task-operation", "status": "loading"}},
	}, "connections": []any{
		map[string]any{"fromNodeId": "role-a", "toNodeId": "target"}, map[string]any{"fromNodeId": "plain-node", "toNodeId": "target"},
		map[string]any{"fromNodeId": "voice-node", "toNodeId": "target"}, map[string]any{"fromNodeId": "clip-node", "toNodeId": "target"},
		map[string]any{"fromNodeId": "role-b", "toNodeId": "target"},
	}}
	raw, err := json.Marshal(f.document)
	if err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&model.CanvasProject{ID: "canvas", UserID: group.ID, Revision: 1, PayloadJSON: string(raw)}).Error; err != nil {
		t.Fatal(err)
	}
	f.profile = modelcatalog.DefaultModelCapabilityConfigForModel("openai-videos", "fixture-video")
	f.profile.Video.References.MaxImages, f.profile.Video.References.MaxVideos, f.profile.Video.References.MaxAudios = 5, 1, 1
	f.profile.Video.Operations, f.profile.Video.DefaultOperation = []string{"reference_to_video"}, "reference_to_video"
	f.profile.Video.GenerateAudio.Supported = true
	version := "fixture-version"
	profileJSON, _ := json.Marshal(f.profile)
	var config map[string]any
	if err := json.Unmarshal(profileJSON, &config); err != nil {
		t.Fatal(err)
	}
	catalog := modelcatalog.NewCatalogResponse(modelcatalog.CatalogSourceSystem, nil, []modelcatalog.PublicChannelCatalog{{ID: "beeftv", Models: []modelcatalog.PublicChannelModel{{ModelKey: "fixture-video", Capability: "video", Available: true, CapabilityConfig: config, VideoCapabilitiesVersion: &version}}}})
	f.catalog = &catalog
	f.g = NewGeneration(db, characterVideoBinder{local: local, catalog: f.catalog}, local.TaskService())
	return f
}

func (f *characterVideoFixture) plan(tx *gorm.DB) (operations.GenerationTarget, [3]int, error) {
	domain := f.g.binder.BindDomain(tx)
	targets, err := operations.GenerationTargets(domain, f.document, []string{"target"})
	if err != nil {
		return operations.GenerationTarget{}, [3]int{}, err
	}
	target := targets[0]
	counts, err := f.g.prepareCharacterQuote(tx, domain, f.group.ID, "canvas", f.document, &target, nil)
	return target, counts, err
}

func (f *characterVideoFixture) updateProfile(t *testing.T) {
	t.Helper()
	raw, err := json.Marshal(f.profile)
	if err != nil {
		t.Fatal(err)
	}
	var config map[string]any
	if err := json.Unmarshal(raw, &config); err != nil {
		t.Fatal(err)
	}
	f.catalog.Channels[0].Models[0].CapabilityConfig = config
}

func (f *characterVideoFixture) removeVoiceNode() {
	var nodes, connections []any
	for _, value := range arrayValues(f.document["nodes"]) {
		node, _ := value.(map[string]any)
		if node["id"] != "voice-node" {
			nodes = append(nodes, value)
		}
	}
	for _, value := range arrayValues(f.document["connections"]) {
		edge, _ := value.(map[string]any)
		if edge["fromNodeId"] != "voice-node" {
			connections = append(connections, value)
		}
	}
	f.document["nodes"], f.document["connections"] = nodes, connections
	target := firstCharacterTarget(f.document, "target")
	metadata := target["metadata"].(map[string]any)
	metadata["videoReferenceOrder"] = []any{"clip-node", "role-b", "plain-node", "role-a"}
	metadata["prompt"] = "@[node:role-a] 和 @角色2 看 @视频1 与 @图片1"
}

func TestTeamCharacterVideoPlanUsesCapabilitiesOrderAndPrice(t *testing.T) {
	f := newCharacterVideoFixture(t)
	if err := f.db.Transaction(func(tx *gorm.DB) error {
		target, counts, err := f.plan(tx)
		if err != nil {
			return err
		}
		if counts != [3]int{5, 1, 1} || len(target.TeamCharacterContext.References) != 7 {
			t.Fatalf("unexpected counts: %v", counts)
		}
		if !strings.HasPrefix(target.Prompt, "@图片3 和 @图片1 看 @视频1，听 @音频1 与 @图片2") || strings.Count(target.Prompt, "声音参考 @音频1") != 2 {
			t.Fatalf("prompt labels do not match emitted references: %q", target.Prompt)
		}
		plan, err := teamCharacterVideoFramePlan(target)
		if err != nil {
			return err
		}
		ids := []string{"clip-node", "voice-node", "role-b", "plain-node", "role-a"}
		for i, id := range ids {
			if plan.References[i].NodeID != id || plan.References[i].Role != "reference" {
				t.Fatalf("unexpected emitted order: %+v", plan.References)
			}
		}
		rate := points.Rate{ModelKey: target.ModelKey, Resolution: "720p", PointsPerSecond: 27, ReferenceRates: []points.VideoReferenceRate{{Operation: "reference_to_video", ReferenceImages: 5, ReferenceVideos: 1, ReferenceAudios: 1, PointsPerSecond: 27}}}
		if _, err := points.New(tx).Save(0, []points.Rate{rate}, "fixture"); err != nil {
			return err
		}
		priceTarget := points.Target{Kind: "video", ModelKey: target.ModelKey, ReferenceImages: counts[0], ReferenceVideos: counts[1], ReferenceAudios: counts[2], Parameters: map[string]string{"size": "16:9", "seconds": "5", "vquality": "720p", "generateAudio": "false", "videoFrameOperation": "reference_to_video"}}
		price, err := points.New(tx).Quote(priceTarget)
		if err != nil || price.Points != 135 {
			t.Fatalf("wrong exact combination price: %+v %v", price, err)
		}
		if err := applyCharacterQuoteReferences(&target, &price); err != nil {
			return err
		}
		snapshot, err := plan.Snapshot()
		if err != nil || price.MediaReferenceSnapshot != snapshot {
			t.Fatalf("charge did not bind emitted order: %q %v", price.MediaReferenceSnapshot, err)
		}
		priceTarget.ReferenceAudios = 0
		if price, err := points.New(tx).Quote(priceTarget); err != nil || price.Points != 135 {
			t.Fatalf("unmatched combination did not use the per-second rate: %+v %v", price, err)
		}
		return nil
	}); err != nil {
		t.Fatal(err)
	}
}

func TestTeamCharacterVideoOrdinaryReferencePlan(t *testing.T) {
	f := newCharacterVideoFixture(t)
	metadata := firstCharacterTarget(f.document, "target")["metadata"].(map[string]any)
	delete(metadata, "videoEditOperation")
	delete(metadata, "videoReferenceOrder")
	if err := f.db.Transaction(func(tx *gorm.DB) error {
		target, counts, err := f.plan(tx)
		if err != nil {
			return err
		}
		if counts != [3]int{5, 1, 1} || !strings.HasPrefix(target.Prompt, "@图片2 和 @图片3 看 @视频1，听 @音频1 与 @图片1") {
			t.Fatalf("ordinary reference count or labels changed: %v %q", counts, target.Prompt)
		}
		rate := points.Rate{ModelKey: target.ModelKey, Resolution: "720p", PointsPerSecond: 27, ReferenceRates: []points.VideoReferenceRate{{ReferenceImages: 5, ReferenceVideos: 1, ReferenceAudios: 1, PointsPerSecond: 27}}}
		if _, err := points.New(tx).Save(0, []points.Rate{rate}, "fixture"); err != nil {
			return err
		}
		priceTarget := points.Target{Kind: "video", ModelKey: target.ModelKey, ReferenceImages: counts[0], ReferenceVideos: counts[1], ReferenceAudios: counts[2], Parameters: map[string]string{"size": "16:9", "seconds": "5", "vquality": "720p", "generateAudio": "false"}}
		price, err := points.New(tx).Quote(priceTarget)
		if err != nil || price.Points != 135 {
			t.Fatalf("ordinary combination was not priced: %+v %v", price, err)
		}
		if err := applyCharacterQuoteReferences(&target, &price); err != nil {
			return err
		}
		want := []string{"plain-node", "role-a", "role-b", "clip-node", "voice-node"}
		if len(target.ReferenceNodeIDs) != len(want) {
			t.Fatalf("wrong quote node count: %v", target.ReferenceNodeIDs)
		}
		for i, id := range want {
			if target.ReferenceNodeIDs[i] != id {
				t.Fatalf("wrong quote node order: %v", target.ReferenceNodeIDs)
			}
		}
		references := model.TeamMediaReferences{}
		for _, slot := range target.TeamCharacterContext.References {
			entry := model.TeamMediaReference{StorageKey: slot.StorageKey}
			switch slot.Kind {
			case "image":
				references.Images = append(references.Images, entry)
			case "video":
				references.Videos = append(references.Videos, entry)
			case "audio":
				references.Audios = append(references.Audios, entry)
			}
		}
		if price.MediaReferenceSnapshot != references.Snapshot() {
			t.Fatal("ordinary price did not bind all media slots")
		}
		if price.ImageReferenceSnapshot != "" {
			t.Fatal("video price incorrectly included the image-only snapshot")
		}
		return nil
	}); err != nil {
		t.Fatal(err)
	}
}

func TestTeamCharacterVideoPartialOrderUsesStableBaseAndLabels(t *testing.T) {
	for _, tc := range []struct {
		name   string
		order  []any
		ids    []string
		prompt string
	}{
		{"empty", []any{}, []string{"plain-node", "role-a", "role-b", "clip-node", "voice-node"}, "@图片2 和 @图片3 看 @视频1，听 @音频1 与 @图片1"},
		{"video-first", []any{"clip-node"}, []string{"clip-node", "plain-node", "role-a", "role-b", "voice-node"}, "@图片2 和 @图片3 看 @视频1，听 @音频1 与 @图片1"},
		{"character-first", []any{"role-b"}, []string{"role-b", "plain-node", "role-a", "clip-node", "voice-node"}, "@图片3 和 @图片1 看 @视频1，听 @音频1 与 @图片2"},
		{"mixed", []any{"voice-node", "role-a"}, []string{"voice-node", "role-a", "plain-node", "role-b", "clip-node"}, "@图片1 和 @图片3 看 @视频1，听 @音频1 与 @图片2"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			f := newCharacterVideoFixture(t)
			firstCharacterTarget(f.document, "target")["metadata"].(map[string]any)["videoReferenceOrder"] = tc.order
			if err := f.db.Transaction(func(tx *gorm.DB) error {
				target, counts, err := f.plan(tx)
				if err != nil {
					return err
				}
				if counts != [3]int{5, 1, 1} || !strings.HasPrefix(target.Prompt, tc.prompt) {
					t.Fatalf("partial order produced inconsistent labels: %v %q", counts, target.Prompt)
				}
				plan, err := teamCharacterVideoFramePlan(target)
				if err != nil {
					return err
				}
				wanted := map[string]bool{"plain-node": true, "role-a": true, "role-b": true, "clip-node": true, "voice-node": true}
				var projected []string
				for _, ref := range plan.References {
					if ref.Role != "reference" {
						t.Fatalf("unexpected frame role: %s", ref.Role)
					}
					if wanted[ref.NodeID] {
						projected = append(projected, ref.NodeID)
					}
				}
				if !reflect.DeepEqual(projected, tc.ids) {
					t.Fatalf("projection=%v want=%v", projected, tc.ids)
				}
				return nil
			}); err != nil {
				t.Fatal(err)
			}
		})
	}
}

func TestTeamCharacterVideoOrderedAudioLabelsFollowEmittedSlots(t *testing.T) {
	f := newCharacterVideoFixture(t)
	data := []byte("ID3\x04\x00\x00\x00\x00\x00\x01")
	other, err := f.local.ResourceService().UploadLocalFile(f.group.ID, "other.mp3", int64(len(data)), "audio", 0, 0, 1000, bytes.NewReader(data))
	if err != nil {
		t.Fatal(err)
	}
	f.document["nodes"] = append(arrayValues(f.document["nodes"]), map[string]any{"id": "other-voice", "type": "audio", "metadata": map[string]any{"storageKey": "resource:" + other.ID}})
	f.document["connections"] = append(arrayValues(f.document["connections"]), map[string]any{"fromNodeId": "other-voice", "toNodeId": "target"})
	metadata := firstCharacterTarget(f.document, "target")["metadata"].(map[string]any)
	metadata["videoReferenceOrder"] = []any{"other-voice", "role-a"}
	metadata["prompt"] = "@[node:role-a] 与 @音频1 和 @音频2"
	f.profile.Video.References.MaxAudios = 2
	f.updateProfile(t)
	if err := f.db.Transaction(func(tx *gorm.DB) error {
		target, counts, err := f.plan(tx)
		if err != nil {
			return err
		}
		if counts != [3]int{5, 1, 2} || !strings.HasPrefix(target.Prompt, "@图片1 与 @音频2 和 @音频1") || strings.Count(target.Prompt, "声音参考 @音频2") != 2 {
			t.Fatalf("ordered audio labels do not match the shared voice: %v %q", counts, target.Prompt)
		}
		return nil
	}); err != nil {
		t.Fatal(err)
	}
}

func TestTeamCharacterVideoCapabilityBoundaries(t *testing.T) {
	for _, scenario := range []string{"three-images", "operation-limit", "insufficient-images", "no-audio-support", "shared-voice", "insufficient-audio", "no-video-support", "missing-version", "unsupported-operation", "unknown-model", "character-first-frame", "ordinary-end-frame", "middle-frame", "duplicate-order", "foreign-order"} {
		t.Run(scenario, func(t *testing.T) {
			f := newCharacterVideoFixture(t)
			switch scenario {
			case "three-images":
				f.profile.Video.References.MaxImages = 3
			case "operation-limit":
				limit := 3
				f.profile.Video.OperationReferences = map[string]modelcatalog.VideoOperationReferences{"reference_to_video": {MaxImages: &limit}}
			case "insufficient-images":
				f.profile.Video.References.MaxImages = 2
			case "no-audio-support":
				f.profile.Video.References.MaxAudios = 0
				f.removeVoiceNode()
			case "shared-voice":
				f.removeVoiceNode()
			case "insufficient-audio":
				data := []byte("ID3\x04\x00\x00\x00\x00\x00\x01")
				resource, err := f.local.ResourceService().UploadLocalFile(f.group.ID, "other.mp3", int64(len(data)), "audio", 0, 0, 1000, bytes.NewReader(data))
				if err != nil {
					t.Fatal(err)
				}
				for _, value := range arrayValues(f.document["nodes"]) {
					node, _ := value.(map[string]any)
					if node["id"] == "voice-node" {
						node["metadata"].(map[string]any)["storageKey"] = "resource:" + resource.ID
					}
				}
			case "no-video-support":
				f.profile.Video.References.MaxVideos = 0
			case "missing-version":
				f.catalog.Channels[0].Models[0].VideoCapabilitiesVersion = nil
			case "unsupported-operation":
				f.profile.Video.Operations = []string{"image_to_video"}
				f.profile.Video.DefaultOperation = "image_to_video"
			case "unknown-model":
				f.catalog.Channels[0].Models[0].Available = false
			case "character-first-frame", "ordinary-end-frame", "middle-frame":
				metadata := firstCharacterTarget(f.document, "target")["metadata"].(map[string]any)
				if scenario == "character-first-frame" {
					metadata["videoStartFrameNodeId"] = "role-a"
				}
				if scenario == "ordinary-end-frame" {
					metadata["videoEndFrameNodeId"] = "plain-node"
				}
				if scenario == "middle-frame" {
					metadata["videoMiddleFrameNodeId"] = "plain-node"
					metadata["videoMiddleFrameTime"] = float64(2)
				}
			case "duplicate-order":
				firstCharacterTarget(f.document, "target")["metadata"].(map[string]any)["videoReferenceOrder"] = []any{"role-a", "role-a"}
			case "foreign-order":
				firstCharacterTarget(f.document, "target")["metadata"].(map[string]any)["videoReferenceOrder"] = []any{"unknown"}
			}
			f.updateProfile(t)
			err := f.db.Transaction(func(tx *gorm.DB) error {
				target, counts, err := f.plan(tx)
				switch scenario {
				case "three-images", "operation-limit":
					if err != nil || counts != [3]int{3, 1, 1} || strings.Contains(target.Prompt, "补充外观参考") {
						t.Fatalf("ordinary image and two character primaries not preserved: %v %v", counts, err)
					}
				case "no-audio-support":
					if err != nil || counts != [3]int{5, 1, 0} || strings.Contains(target.Prompt, "声音参考") {
						t.Fatalf("unsupported voice was included: %v %v", counts, err)
					}
				case "shared-voice":
					if err != nil || counts != [3]int{5, 1, 1} || strings.Count(target.Prompt, "声音参考 @音频1") != 2 {
						t.Fatalf("shared voice was not deduplicated: %v %v", counts, err)
					}
				default:
					if err == nil {
						t.Fatalf("%s was accepted", scenario)
					}
				}
				return nil
			})
			if err != nil {
				t.Fatal(err)
			}
		})
	}
}
