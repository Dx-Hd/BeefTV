package team

import (
	"bytes"
	"encoding/json"
	"errors"
	"strings"
	"sync"
	"testing"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/project"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

func linkedCharacterFixture(t *testing.T) (canvasCopyFixture, string) {
	t.Helper()
	f := newCanvasCopyFixture(t)
	projects := project.New(repository.New(f.db), project.Dependencies{})
	item, err := projects.CreateProject(f.teamID, project.CreateProjectRequest{Name: "角色项目"})
	if err != nil {
		t.Fatal(err)
	}
	if _, err := f.workspace.CreateCanvas(f.editor, json.RawMessage(`{"id":"character-canvas","revision":0,"title":"画布","nodes":[],"connections":[]}`)); err != nil {
		t.Fatal(err)
	}
	if _, err := f.workspace.AssignCanvasProject(f.editor, "character-canvas", item.ID, 1); err != nil {
		t.Fatal(err)
	}
	return f, item.ID
}

func TestTeamCanvasCharacterVersionAndVoiceLifecycle(t *testing.T) {
	f, projectID := linkedCharacterFixture(t)
	request := CanvasCharacterEdit{CanvasID: "character-canvas", Name: "测试角色", Definition: map[string]any{"role": "主角", "aliases": []any{"小甲"}, "apiKey": "must-not-export"}}
	if _, err := f.workspace.CreateCanvasProjectCharacter(f.viewer, projectID, request); !errors.Is(err, ErrForbidden) {
		t.Fatalf("viewer created character: %v", err)
	}
	if _, err := f.workspace.CreateCanvasProjectCharacter(f.outsider, projectID, request); !errors.Is(err, gorm.ErrRecordNotFound) {
		t.Fatalf("foreign created character: %v", err)
	}
	if _, err := f.workspace.CanvasProjectCharacters(f.viewer, "unlinked", projectID); !errors.Is(err, gorm.ErrRecordNotFound) {
		t.Fatalf("unlinked canvas read: %v", err)
	}
	var before int64
	if err := f.db.Model(&model.VoiceProfile{}).Where("user_id = ?", f.teamID).Count(&before).Error; err != nil {
		t.Fatal(err)
	}
	voices, err := f.workspace.CanvasProjectVoiceProfiles(f.viewer, request.CanvasID, projectID)
	if err != nil || len(voices) == 0 || !strings.HasPrefix(voices[0].ID, "builtin:") {
		t.Fatalf("read-only voice catalog: %+v %v", voices, err)
	}
	var after int64
	if err := f.db.Model(&model.VoiceProfile{}).Where("user_id = ?", f.teamID).Count(&after).Error; err != nil || after != before {
		t.Fatalf("viewer read created profiles: %d %d %v", before, after, err)
	}
	created, err := f.workspace.CreateCanvasProjectCharacter(f.editor, projectID, request)
	if err != nil {
		t.Fatal(err)
	}
	if _, ok := created.Character.Definition["apiKey"]; ok {
		t.Fatal("private definition field returned")
	}
	firstVersion := created.Character.VersionID
	request.VersionID, request.Name, request.Definition = firstVersion, "新版角色", map[string]any{"role": "配角"}
	updated, err := f.workspace.UpdateCanvasProjectCharacter(f.editor, projectID, created.Asset.ID, request)
	if err != nil || updated.Character.VersionID == firstVersion {
		t.Fatalf("update: %+v %v", updated, err)
	}
	if _, err := f.workspace.UpdateCanvasProjectCharacter(f.editor, projectID, created.Asset.ID, request); err == nil {
		t.Fatal("stale version was updated")
	} else {
		requireCanvasCopyConflict(t, err)
	}
	old, err := f.workspace.CanvasProjectCharacter(f.viewer, request.CanvasID, projectID, created.Asset.ID, firstVersion)
	if err != nil || old.Character.Definition["role"] != "主角" {
		t.Fatalf("pinned version: %+v %v", old, err)
	}
	current, err := f.workspace.CanvasProjectCharacter(f.viewer, request.CanvasID, projectID, created.Asset.ID, "")
	if err != nil || current.Character.VersionID != updated.Character.VersionID || current.Character.Definition["role"] != "配角" {
		t.Fatalf("current version: %+v %v", current, err)
	}
	if _, err := f.workspace.CanvasProjectCharacter(f.outsider, request.CanvasID, projectID, created.Asset.ID, ""); !errors.Is(err, gorm.ErrRecordNotFound) {
		t.Fatalf("foreign read: %v", err)
	}
	bad := CanvasCharacterRepresentations{CanvasID: request.CanvasID, VersionID: updated.Character.VersionID, Representations: []project.CharacterRepresentationInput{{Role: "primary", ResourceID: "foreign-preview"}}}
	if _, err := f.workspace.ReplaceCanvasCharacterRepresentations(f.editor, projectID, created.Asset.ID, bad); err == nil {
		t.Fatal("foreign representation accepted")
	}
	bad.Representations[0].ResourceID = "copy-preview"
	withImage, err := f.workspace.ReplaceCanvasCharacterRepresentations(f.editor, projectID, created.Asset.ID, bad)
	if err != nil || len(withImage.Character.Representations) != 1 || withImage.Character.Representations[0].ResourceID != "copy-preview" {
		t.Fatalf("team representation: %+v %v", withImage, err)
	}
	if _, err := f.workspace.BindCanvasCharacterVoice(f.editor, projectID, created.Asset.ID, CanvasCharacterVoice{CanvasID: request.CanvasID, VersionID: withImage.Character.VersionID, VoiceProfileID: voices[0].ID, Instructions: "轻声"}); err == nil {
		t.Fatal("unsupported voice instructions were accepted")
	}
	if _, err := f.workspace.BindCanvasCharacterVoice(f.editor, projectID, created.Asset.ID, CanvasCharacterVoice{CanvasID: request.CanvasID, VersionID: withImage.Character.VersionID, VoiceProfileID: "builtin:not-a-voice"}); err == nil {
		t.Fatal("unknown builtin voice was accepted")
	}
	builtin, err := f.workspace.BindCanvasCharacterVoice(f.editor, projectID, created.Asset.ID, CanvasCharacterVoice{CanvasID: request.CanvasID, VersionID: withImage.Character.VersionID, VoiceProfileID: voices[0].ID})
	if err != nil || builtin.Character.Voice == nil || builtin.Character.Voice.Profile.VoiceKey != voices[0].VoiceKey || strings.HasPrefix(builtin.Character.Voice.Profile.ID, "builtin:") {
		t.Fatalf("builtin voice binding: %+v %v", builtin, err)
	}
	if err := f.db.Create(&model.Resource{ID: "voice-owned", UserID: f.teamID, Kind: "audio", Status: model.ResourceStatusReady, MimeType: "audio/wav"}).Error; err != nil {
		t.Fatal(err)
	}
	if err := f.db.Create(&model.Resource{ID: "voice-foreign", UserID: "other", Kind: "audio", Status: model.ResourceStatusReady, MimeType: "audio/wav"}).Error; err != nil {
		t.Fatal(err)
	}
	voice := CanvasCharacterVoice{CanvasID: request.CanvasID, VersionID: builtin.Character.VersionID, SampleResourceID: "voice-foreign"}
	if _, err := f.workspace.BindCanvasCharacterVoice(f.editor, projectID, created.Asset.ID, voice); err == nil {
		t.Fatal("foreign sample accepted")
	}
	voice.SampleResourceID = "voice-owned"
	withVoice, err := f.workspace.BindCanvasCharacterVoice(f.editor, projectID, created.Asset.ID, voice)
	if err != nil || withVoice.Character.Voice == nil || withVoice.Character.Voice.Profile.SampleResourceID != "voice-owned" {
		t.Fatalf("bind voice: %+v %v", withVoice, err)
	}
	if _, err := f.workspace.UnbindCanvasCharacterVoice(f.viewer, request.CanvasID, projectID, created.Asset.ID, withVoice.Character.VersionID); !errors.Is(err, ErrForbidden) {
		t.Fatalf("viewer unbound voice: %v", err)
	}
	withoutVoice, err := f.workspace.UnbindCanvasCharacterVoice(f.editor, request.CanvasID, projectID, created.Asset.ID, withVoice.Character.VersionID)
	if err != nil || withoutVoice.Character.Voice != nil || withoutVoice.Character.VoiceStatus != "missing" {
		t.Fatalf("unbind voice: %+v %v", withoutVoice, err)
	}
	pinnedVoice, err := f.workspace.CanvasProjectCharacter(f.viewer, request.CanvasID, projectID, created.Asset.ID, withVoice.Character.VersionID)
	if err != nil || pinnedVoice.Character.Voice == nil {
		t.Fatalf("pinned voice lost: %+v %v", pinnedVoice, err)
	}
	list, err := f.workspace.CanvasProjectCharacters(f.viewer, request.CanvasID, projectID)
	if err != nil || len(list) != 1 || list[0].Character.VersionID != withoutVoice.Character.VersionID {
		t.Fatalf("character list: %+v %v", list, err)
	}
	otherProject, err := project.New(repository.New(f.db), project.Dependencies{}).CreateProject(f.teamID, project.CreateProjectRequest{Name: "其他项目"})
	if err != nil {
		t.Fatal(err)
	}
	otherCharacter, err := project.New(repository.New(f.db), project.Dependencies{}).CreateProjectCharacter(f.teamID, otherProject.ID, project.CreateProjectCharacterRequest{Name: "其他项目角色"})
	if err != nil {
		t.Fatal(err)
	}
	if _, err := f.workspace.CanvasProjectCharacter(f.viewer, request.CanvasID, projectID, otherCharacter.Asset.ID, ""); !errors.Is(err, gorm.ErrRecordNotFound) {
		t.Fatalf("unlinked project character read: %v", err)
	}
	if _, err := f.workspace.CanvasProjectCharacter(f.viewer, request.CanvasID, projectID, created.Asset.ID, otherCharacter.Character.VersionID); err == nil {
		t.Fatal("another character version was accepted")
	}
	if err := f.db.Model(&model.Resource{}).Where("id = ?", "voice-owned").Update("status", "deleted").Error; err != nil {
		t.Fatal(err)
	}
	pinnedVoice, err = f.workspace.CanvasProjectCharacter(f.viewer, request.CanvasID, projectID, created.Asset.ID, withVoice.Character.VersionID)
	if err != nil || pinnedVoice.Character.Voice != nil || pinnedVoice.Character.VoiceStatus != "unavailable" {
		t.Fatalf("removed voice remained available: %+v %v", pinnedVoice, err)
	}
	if err := f.members.UpdateMember(f.teamID, f.memberID, f.owner, RoleViewer, nil); err != nil {
		t.Fatal(err)
	}
	if _, err := f.workspace.UpdateCanvasProjectCharacter(f.editor, projectID, created.Asset.ID, CanvasCharacterEdit{CanvasID: request.CanvasID, VersionID: withoutVoice.Character.VersionID, Name: "无权修改"}); !errors.Is(err, ErrForbidden) {
		t.Fatalf("revoked editor still wrote: %v", err)
	}
}

func TestTeamCanvasCharacterVoiceBindingRollsBackProfile(t *testing.T) {
	f, projectID := linkedCharacterFixture(t)
	character, err := f.workspace.CreateCanvasProjectCharacter(f.editor, projectID, CanvasCharacterEdit{CanvasID: "character-canvas", Name: "角色"})
	if err != nil {
		t.Fatal(err)
	}
	if err := f.db.Create(&model.Resource{ID: "rollback-voice", UserID: f.teamID, Kind: "audio", Status: model.ResourceStatusReady, MimeType: "audio/wav"}).Error; err != nil {
		t.Fatal(err)
	}
	name := "test:fail-character-version"
	if err := f.db.Callback().Create().Before("gorm:create").Register(name, func(tx *gorm.DB) {
		if tx.Statement.Table == "asset_versions" {
			tx.AddError(errors.New("synthetic version write failure"))
		}
	}); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = f.db.Callback().Create().Remove(name) })
	_, err = f.workspace.BindCanvasCharacterVoice(f.editor, projectID, character.Asset.ID, CanvasCharacterVoice{CanvasID: "character-canvas", VersionID: character.Character.VersionID, SampleResourceID: "rollback-voice"})
	if err == nil {
		t.Fatal("synthetic version failure succeeded")
	}
	var count int64
	if err := f.db.Model(&model.VoiceProfile{}).Where("user_id = ? AND sample_resource_id = ?", f.teamID, "rollback-voice").Count(&count).Error; err != nil || count != 0 {
		t.Fatalf("orphan voice profile persisted: %d %v", count, err)
	}
}

func TestTeamCanvasCharacterConcurrentEditsRequireCurrentVersion(t *testing.T) {
	f, projectID := linkedCharacterFixture(t)
	character, err := f.workspace.CreateCanvasProjectCharacter(f.editor, projectID, CanvasCharacterEdit{CanvasID: "character-canvas", Name: "角色"})
	if err != nil {
		t.Fatal(err)
	}
	start := make(chan struct{})
	var wg sync.WaitGroup
	errs := make([]error, 2)
	for i := range errs {
		wg.Add(1)
		go func(i int) {
			defer wg.Done()
			<-start
			_, errs[i] = f.workspace.UpdateCanvasProjectCharacter(f.editor, projectID, character.Asset.ID, CanvasCharacterEdit{CanvasID: "character-canvas", VersionID: character.Character.VersionID, Name: []string{"甲", "乙"}[i]})
		}(i)
	}
	close(start)
	wg.Wait()
	if (errs[0] == nil) == (errs[1] == nil) {
		t.Fatalf("expected one current-version update: %v %v", errs[0], errs[1])
	}
	var count int64
	if err := f.db.Model(&model.AssetVersion{}).Where("asset_id = ?", character.Asset.ID).Count(&count).Error; err != nil || count != 2 {
		t.Fatalf("versions=%d err=%v", count, err)
	}
}

func TestTeamCanvasCharacterProjectionHidesForeignAndPrivateData(t *testing.T) {
	f, projectID := linkedCharacterFixture(t)
	character, err := f.workspace.CreateCanvasProjectCharacter(f.editor, projectID, CanvasCharacterEdit{CanvasID: "character-canvas", Name: "角色"})
	if err != nil {
		t.Fatal(err)
	}
	if err := f.db.Model(&model.AssetVersion{}).Where("id = ?", character.Character.VersionID).Update("definition_json", `{"role":"/api/resources/private/file","apiKey":"private-secret","appearance":"可公开描述"}`).Error; err != nil {
		t.Fatal(err)
	}
	if err := f.db.Create(&model.AssetRepresentation{ID: "foreign-representation", AssetVersionID: character.Character.VersionID, ResourceID: "foreign-preview", MediaType: "image", Role: "primary"}).Error; err != nil {
		t.Fatal(err)
	}
	got, err := f.workspace.CanvasProjectCharacter(f.viewer, "character-canvas", projectID, character.Asset.ID, "")
	if err != nil {
		t.Fatal(err)
	}
	encoded, _ := json.Marshal(got)
	for _, forbidden := range []string{"private-secret", "/api/resources/", "foreign-preview", "apiKey"} {
		if strings.Contains(string(encoded), forbidden) {
			t.Fatalf("leaked %q: %s", forbidden, encoded)
		}
	}
	if got.Character.Definition["appearance"] != "可公开描述" || len(got.Character.Representations) != 0 {
		t.Fatalf("projection: %+v", got.Character)
	}
}
func TestTeamCharacterCreatedByWorkspaceFeedsMediaPlan(t *testing.T) {
	f, projectID := linkedCharacterFixture(t)
	local := app.NewLocal(repository.New(f.db), t.TempDir())
	t.Cleanup(func() { _ = local.Close() })
	picture := artCritiqueTestPNG(t, 33)
	image, err := local.ResourceService().UploadLocalFile(f.teamID, "character.png", int64(len(picture)), "image", 2, 2, 0, bytes.NewReader(picture))
	if err != nil {
		t.Fatal(err)
	}
	voiceBytes := []byte("ID3\x04\x00\x00\x00\x00\x00\x00")
	voice, err := local.ResourceService().UploadLocalFile(f.teamID, "voice.mp3", int64(len(voiceBytes)), "audio", 0, 0, 1000, bytes.NewReader(voiceBytes))
	if err != nil {
		t.Fatal(err)
	}
	created, err := f.workspace.CreateCanvasProjectCharacter(f.editor, projectID, CanvasCharacterEdit{CanvasID: "character-canvas", Name: "角色", Definition: map[string]any{"role": "守门人"}})
	if err != nil {
		t.Fatal(err)
	}
	withImage, err := f.workspace.ReplaceCanvasCharacterRepresentations(f.editor, projectID, created.Asset.ID, CanvasCharacterRepresentations{CanvasID: "character-canvas", VersionID: created.Character.VersionID, Representations: []project.CharacterRepresentationInput{{Role: "primary", ResourceID: image.ID}}})
	if err != nil {
		t.Fatal(err)
	}
	withVoice, err := f.workspace.BindCanvasCharacterVoice(f.editor, projectID, created.Asset.ID, CanvasCharacterVoice{CanvasID: "character-canvas", VersionID: withImage.Character.VersionID, SampleResourceID: voice.ID})
	if err != nil {
		t.Fatal(err)
	}
	resolve := func(policy, version string) (characterMediaSelection, error) {
		var selected characterMediaSelection
		err := f.db.Transaction(func(tx *gorm.DB) error {
			resources := &characterMediaResources{tx: tx, domain: local.TeamTextDomainBinder().BindDomain(tx), teamID: f.teamID}
			var err error
			selected, err = resolveCharacterMedia(resources, "character-canvas", "character-node", map[string]any{"workflowKind": "character", "characterAssetId": created.Asset.ID, "characterVersionPolicy": policy, "characterVersionId": version}, 1, true)
			return err
		})
		return selected, err
	}
	current, err := resolve("current", "")
	if err != nil || current.VersionID != withVoice.Character.VersionID || len(current.Images) != 1 || current.Images[0].Content.SHA256 != artCritiqueDigest(picture) || current.Voice == nil || current.Voice.Content.SHA256 != artCritiqueDigest(voiceBytes) || !strings.Contains(current.Prompt, "守门人") {
		t.Fatalf("current media plan: %+v %v", current, err)
	}
	pinned, err := resolve("pinned", withImage.Character.VersionID)
	if err != nil || pinned.VersionID != withImage.Character.VersionID || len(pinned.Images) != 1 || pinned.Voice != nil {
		t.Fatalf("pinned media plan: %+v %v", pinned, err)
	}
}
