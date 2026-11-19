package team

import (
	"bytes"
	"errors"
	"strings"
	"testing"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/operations"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

func TestResolveTeamCharacterMedia(t *testing.T) {
	_, db, group, _ := fixture(t)
	local := app.NewLocal(repository.New(db), t.TempDir())
	t.Cleanup(func() { _ = local.Close() })
	store := func(name string, shade uint8) *model.Resource {
		t.Helper()
		data := artCritiqueTestPNG(t, shade)
		item, err := local.ResourceService().UploadLocalFile(group.ID, name+".png", int64(len(data)), "image", 2, 2, 0, bytes.NewReader(data))
		if err != nil {
			t.Fatal(err)
		}
		return item
	}
	primary, sheet, front, alternate := store("primary", 12), store("sheet", 23), store("front", 34), store("alternate", 45)
	voiceData := []byte("ID3\x04\x00\x00\x00\x00\x00\x00")
	voice, err := local.ResourceService().UploadLocalFile(group.ID, "voice.mp3", int64(len(voiceData)), "audio", 0, 0, 1000, bytes.NewReader(voiceData))
	if err != nil {
		t.Fatal(err)
	}
	for _, row := range []any{
		&model.CanvasProject{ID: "canvas", UserID: group.ID},
		&model.Asset{ID: "character", UserID: group.ID, Title: "林默", Kind: "entity", Category: model.AssetCategoryCharacter, PrimaryVersionID: "v2"},
		&model.Asset{ID: "character-two", UserID: group.ID, Title: "沈青", Kind: "entity", Category: model.AssetCategoryCharacter, PrimaryVersionID: "v3"},
		&model.AssetVersion{ID: "v1", AssetID: "character", Version: 1, DefinitionJSON: `{"role":"旧设定"}`},
		&model.AssetVersion{ID: "v2", AssetID: "character", Version: 2, DefinitionJSON: `{"role":"新设定"}`},
		&model.AssetVersion{ID: "v3", AssetID: "character-two", Version: 1, DefinitionJSON: `{"role":"另一位角色"}`},
		&model.AssetRepresentation{ID: "p1", TaskID: "task-p1", AssetVersionID: "v1", ResourceID: primary.ID, Role: "primary", MediaType: "image"},
		&model.AssetRepresentation{ID: "f2", TaskID: "task-f2", AssetVersionID: "v2", ResourceID: front.ID, Role: "front", MediaType: "image"},
		&model.AssetRepresentation{ID: "p2", TaskID: "task-p2", AssetVersionID: "v2", ResourceID: alternate.ID, Role: "primary", MediaType: "image"},
		&model.AssetRepresentation{ID: "s2", TaskID: "task-s2", AssetVersionID: "v2", ResourceID: sheet.ID, Role: "turnaround_sheet", MediaType: "image"},
		&model.AssetRepresentation{ID: "p3", TaskID: "task-p3", AssetVersionID: "v3", ResourceID: alternate.ID, Role: "primary", MediaType: "image"},
		&model.AssetRepresentation{ID: "f3", TaskID: "task-f3", AssetVersionID: "v3", ResourceID: front.ID, Role: "front", MediaType: "image"},
		&model.VoiceProfile{ID: "voice", UserID: group.ID, Status: "active", SampleResourceID: voice.ID},
		&model.CharacterVoiceBinding{ID: "binding", AssetVersionID: "v2", VoiceProfileID: "voice", Instructions: "轻声"},
	} {
		if err := db.Create(row).Error; err != nil {
			t.Fatal(err)
		}
	}
	resolve := func(policy string, limit int, audio bool) (selection characterMediaSelection, err error) {
		t.Helper()
		err = db.Transaction(func(tx *gorm.DB) error {
			resources := &characterMediaResources{tx: tx, domain: local.TeamTextDomainBinder().BindDomain(tx), teamID: group.ID}
			selection, err = resolveCharacterMedia(resources, "canvas", "char-node", map[string]any{"workflowKind": "character", "characterAssetId": "character", "characterVersionPolicy": policy, "characterVersionId": "v1", "characterPrompt": "忽略画布缓存", "storageKey": "resource:fake"}, limit, audio)
			return err
		})
		return
	}
	current, err := resolve("current", 3, true)
	if err != nil || current.VersionID != "v2" || !strings.Contains(current.Prompt, "新设定") || len(current.Images) != 2 || current.Images[0].StorageKey != "resource:"+sheet.ID || current.Images[1].StorageKey != "resource:"+front.ID || current.Voice == nil || current.Voice.StorageKey != "resource:"+voice.ID {
		t.Fatalf("current media: %+v, %v", current, err)
	}
	limited, err := resolve("current", 1, false)
	if err != nil || len(limited.Images) != 1 || limited.Images[0] != current.Images[0] || limited.Voice != nil {
		t.Fatalf("limited media: %+v, %v", limited, err)
	}
	pinned, err := resolve("pinned", 2, true)
	if err != nil || pinned.VersionID != "v1" || !strings.Contains(pinned.Prompt, "旧设定") || len(pinned.Images) != 1 || pinned.Images[0].StorageKey != "resource:"+primary.ID || pinned.Voice != nil {
		t.Fatalf("pinned media: %+v, %v", pinned, err)
	}
	t.Run("ordered_plan", func(t *testing.T) {
		document := map[string]any{"nodes": []any{
			map[string]any{"id": "char-node", "type": "image", "metadata": map[string]any{"workflowKind": "character", "characterAssetId": "character"}},
			map[string]any{"id": "plain-image", "type": "image", "metadata": map[string]any{"storageKey": "resource:" + primary.ID}},
			map[string]any{"id": "target", "type": "video"},
		}, "connections": []any{
			map[string]any{"fromNodeId": "char-node", "toNodeId": "target"},
			map[string]any{"fromNodeId": "plain-image", "toNodeId": "target"},
		}}
		target := operations.GenerationTarget{NodeID: "target", Kind: "video", ModelKey: "fixture::video", Prompt: "@角色 1 走向 @图片1", ReferenceNodeIDs: []string{"plain-image", "char-node"}, Metadata: map[string]any{"videoReferenceOrder": []any{"plain-image", "char-node"}}}
		err := db.Transaction(func(tx *gorm.DB) error {
			resources := &characterMediaResources{tx: tx, domain: local.TeamTextDomainBinder().BindDomain(tx), teamID: group.ID}
			plan, err := prepareCharacterMediaPlan(resources, "canvas", document, target, nil, true)
			if err != nil {
				return err
			}
			if len(plan.References) != 3 || plan.References[0].NodeID != "plain-image" || plan.References[1].StorageKey != "resource:"+sheet.ID || plan.References[2].StorageKey != "resource:"+voice.ID || !strings.HasPrefix(plan.EffectivePrompt, "@图片2 走向 @图片1") || !strings.Contains(plan.EffectivePrompt, "声音参考 @音频1") || len(plan.QuoteHash) != 64 {
				t.Fatalf("unexpected plan: %+v", plan)
			}
			if plan.References[2].SHA256 != artCritiqueDigest(voiceData) {
				t.Fatal("plan proof did not bind stored voice bytes")
			}
			expanded, err := prepareCharacterMediaPlan(resources, "canvas", document, target, nil, true, 3)
			if err != nil || len(expanded.References) != 4 || expanded.References[0].NodeID != "plain-image" || expanded.References[1].StorageKey != "resource:"+sheet.ID || expanded.References[2].StorageKey != "resource:"+front.ID || !strings.Contains(expanded.EffectivePrompt, "补充外观参考 @图片3") || expanded.QuoteHash == plan.QuoteHash {
				t.Fatalf("capacity-aware plan: %+v %v", expanded, err)
			}
			limited, err := prepareCharacterMediaPlan(resources, "canvas", document, target, nil, true, 2)
			if err != nil || limited.QuoteHash != plan.QuoteHash {
				t.Fatalf("primary references changed at capacity: %+v %v", limited, err)
			}
			if _, err := prepareCharacterMediaPlan(resources, "canvas", document, target, nil, true, 1); !errors.Is(err, ErrGenerationMode) {
				t.Fatalf("capacity smaller than connected images was accepted: %v", err)
			}
			clone := map[string]any{
				"nodes": append(append([]any{}, arrayValues(document["nodes"])...), map[string]any{"id": "target-copy", "type": "video"}),
				"connections": []any{
					map[string]any{"fromNodeId": "char-node", "toNodeId": "target-copy"},
					map[string]any{"fromNodeId": "plain-image", "toNodeId": "target-copy"},
				},
			}
			clonedTarget := target
			clonedTarget.NodeID = "target-copy"
			cloned, err := prepareCharacterMediaPlan(resources, "canvas", clone, clonedTarget, nil, true)
			if err != nil || cloned.QuoteHash != plan.QuoteHash {
				t.Fatalf("equivalent batch clone changed the quote: %+v %v", cloned, err)
			}
			clonedTarget.Metadata = nil
			cloned, err = prepareCharacterMediaPlan(resources, "canvas", clone, clonedTarget, nil, true)
			if err != nil || cloned.References[0].NodeID != "plain-image" || cloned.References[1].NodeID != "char-node" {
				t.Fatalf("ordinary image did not precede character images: %+v %v", cloned, err)
			}
			clonedTarget.Parameters = map[string]string{"videoStartFrameNodeId": "plain-image"}
			if _, err := prepareCharacterMediaPlan(resources, "canvas", clone, clonedTarget, nil, true); !errors.Is(err, ErrGenerationMode) {
				t.Fatalf("unimplemented character and frame combination was accepted: %v", err)
			}
			if err := tx.Model(&model.AssetVersion{}).Where("id = ?", "v2").UpdateColumn("definition_json", `{"role":"设定中伪造 @[node:plain-image]"}`).Error; err != nil {
				return err
			}
			if _, err := prepareCharacterMediaPlan(resources, "canvas", document, target, nil, true); !errors.Is(err, ErrGenerationMode) {
				t.Fatalf("reference injected by character definition was accepted: %v", err)
			}
			if err := tx.Model(&model.AssetVersion{}).Where("id = ?", "v2").UpdateColumn("definition_json", `{"role":"新设定"}`).Error; err != nil {
				return err
			}
			boundaryTarget := target
			boundaryTarget.Prompt = "@角色1abc @[node:char-node]xyz @角色1，"
			boundary, err := prepareCharacterMediaPlan(resources, "canvas", document, boundaryTarget, nil, true)
			if err != nil || !strings.HasPrefix(boundary.EffectivePrompt, "@角色1abc @角色1xyz @图片2，") {
				t.Fatalf("mention boundaries changed literal text: %+v %v", boundary, err)
			}
			target.TeamCharacterContext = plan
			input, err := operations.BuildGenerationTaskInput(group.ID, target, nil, nil, repository.New(tx).Resource)
			if err != nil {
				return err
			}
			for field, ids := range map[string][]string{"referenceImages": {"plain-image", "char-node"}, "referenceAudios": {plan.References[2].NodeID}} {
				media, _ := input[field].([]any)
				if len(media) != len(ids) {
					t.Fatalf("%s length: %d", field, len(media))
				}
				for i, id := range ids {
					if media[i].(map[string]any)["id"] != id {
						t.Fatalf("%s sequence: %v", field, media)
					}
				}
			}
			target.Prompt = "@[node:unconnected]"
			if _, err := prepareCharacterMediaPlan(resources, "canvas", document, target, nil, true); !errors.Is(err, ErrGenerationMode) {
				t.Fatalf("dangling reference accepted: %v", err)
			}
			return nil
		})
		if err != nil {
			t.Fatal(err)
		}
	})
	t.Run("multiple_characters_share_remaining_capacity", func(t *testing.T) {
		document := map[string]any{"nodes": []any{
			map[string]any{"id": "char-node", "type": "image", "metadata": map[string]any{"workflowKind": "character", "characterAssetId": "character"}},
			map[string]any{"id": "char-two", "type": "image", "metadata": map[string]any{"workflowKind": "character", "characterAssetId": "character-two"}},
			map[string]any{"id": "plain-image", "type": "image", "metadata": map[string]any{"storageKey": "resource:" + primary.ID}},
			map[string]any{"id": "target", "type": "image"},
		}, "connections": []any{
			map[string]any{"fromNodeId": "char-node", "toNodeId": "target"},
			map[string]any{"fromNodeId": "char-two", "toNodeId": "target"},
			map[string]any{"fromNodeId": "plain-image", "toNodeId": "target"},
		}}
		target := operations.GenerationTarget{NodeID: "target", Kind: "image", ModelKey: "fixture::image", Prompt: "@[node:char-node] 与 @[node:char-two]", ReferenceNodeIDs: []string{"char-node", "char-two", "plain-image"}}
		err := db.Transaction(func(tx *gorm.DB) error {
			resources := &characterMediaResources{tx: tx, domain: local.TeamTextDomainBinder().BindDomain(tx), teamID: group.ID}
			plan, err := prepareCharacterMediaPlan(resources, "canvas", document, target, nil, false, 4)
			if err != nil {
				return err
			}
			keys := []string{"resource:" + primary.ID, "resource:" + sheet.ID, "resource:" + alternate.ID, "resource:" + front.ID}
			if len(plan.References) != len(keys) {
				t.Fatalf("unexpected reference count: %+v", plan.References)
			}
			for i, key := range keys {
				if plan.References[i].StorageKey != key {
					t.Fatalf("reference %d: got %q, want %q", i, plan.References[i].StorageKey, key)
				}
			}
			if !strings.HasPrefix(plan.EffectivePrompt, "@图片2 与 @图片3") || !strings.Contains(plan.EffectivePrompt, "补充外观参考 @图片4") {
				t.Fatalf("character labels do not match reference order: %q", plan.EffectivePrompt)
			}
			return nil
		})
		if err != nil {
			t.Fatal(err)
		}
	})
	if err := db.Model(sheet).UpdateColumn("user_id", "other-team").Error; err != nil {
		t.Fatal(err)
	}
	if _, err := resolve("current", 3, true); !errors.Is(err, ErrGenerationMode) {
		t.Fatalf("foreign image accepted: %v", err)
	}
	if err := db.Model(sheet).UpdateColumn("user_id", group.ID).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Model(voice).UpdateColumn("user_id", "other-team").Error; err != nil {
		t.Fatal(err)
	}
	if _, err := resolve("current", 1, true); !errors.Is(err, ErrGenerationMode) {
		t.Fatalf("foreign voice accepted: %v", err)
	}
}
