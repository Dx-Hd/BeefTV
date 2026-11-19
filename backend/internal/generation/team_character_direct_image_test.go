package generation

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"image"
	"image/color"
	"image/png"
	"mime/multipart"
	"path/filepath"
	"strings"
	"testing"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/driver/sqlite"
	"gorm.io/gorm"
	"gorm.io/gorm/logger"
)

func TestTeamCharacterDirectImageBindsActualMultipartBytes(t *testing.T) {
	db, err := gorm.Open(sqlite.Open(filepath.Join(t.TempDir(), "character.db")), &gorm.Config{Logger: logger.Default.LogMode(logger.Silent)})
	if err != nil {
		t.Fatal(err)
	}
	conn, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = conn.Close() })
	if err := db.AutoMigrate(&model.Team{}, &model.Task{}, &model.TeamGenerationCharge{}); err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&model.Team{ID: "team", WorkspaceID: "owner", Name: "team"}).Error; err != nil {
		t.Fatal(err)
	}
	pngBytes := func(red uint8) []byte {
		picture := image.NewRGBA(image.Rect(0, 0, 1, 1))
		picture.Set(0, 0, color.RGBA{R: red, A: 255})
		var output bytes.Buffer
		if err := png.Encode(&output, picture); err != nil {
			t.Fatal(err)
		}
		return output.Bytes()
	}
	original, changed := pngBytes(100), pngBytes(200)
	digest := sha256.Sum256(original)
	proof := strings.Repeat("a", 64)
	character := &model.TeamMediaCharacterContext{ProofHash: proof, EffectivePrompt: "fixture", References: []model.TeamMediaCharacterReference{{TeamVideoFirstFrameReference: model.TeamVideoFirstFrameReference{NodeID: "portrait", Kind: "image", StorageKey: "resource:source"}, SHA256: hex.EncodeToString(digest[:]), Bytes: int64(len(original)), MIME: "image/png"}}}
	input := Input{Prompt: "fixture", ReferenceImages: []Media{{ID: "portrait", StorageKey: "resource:source", MimeType: "image/png"}}, TeamCharacterContext: character}
	inputJSON, _ := json.Marshal(input)
	task := model.Task{ID: "task", UserID: "team", Type: "canvas_image", Status: model.TaskStatusRunning, RouteRun: 1, InputJSON: string(inputJSON)}
	refs := model.TeamMediaReferences{Images: []model.TeamMediaReference{{StorageKey: "resource:source"}}}
	charge := model.TeamGenerationCharge{ID: "charge", TeamID: "team", MemberID: "member", OperationID: "op", TaskID: "task", RouteRun: 1, Status: "reserved", Kind: "image", ModelKey: "channel::image", Resolution: "1024x1024", Quality: "medium", ImageReferenceSnapshot: model.TeamImageReferenceSnapshot([]string{"resource:source"}), MediaReferenceSnapshot: refs.Snapshot(), MediaCharacterProofHash: proof}
	if err := db.Create(&task).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&charge).Error; err != nil {
		t.Fatal(err)
	}
	resources := teamImageEditResources{owner: "team", images: map[string][]byte{"source": original}}
	guard := NewTeamPricingGuard(repository.New(db))
	ctx := WithRuntime(context.Background(), Runtime{TeamPricing: guard, Resources: resources, Call: CallMeta{UserID: "team", TaskID: "task", RequestKind: "create"}})
	config := Config{Model: "image", InterfaceType: "openai-image"}
	body := func(data []byte) (string, []byte) {
		var buffer bytes.Buffer
		writer := multipart.NewWriter(&buffer)
		for key, value := range map[string]string{"model": "image", "prompt": "fixture", "n": "1", "size": "1024x1024", "quality": "medium"} {
			if err := writer.WriteField(key, value); err != nil {
				t.Fatal(err)
			}
		}
		if err := writeMediaPart(writer, "image", Media{DataURL: DataURL("image/png", data)}); err != nil {
			t.Fatal(err)
		}
		if err := writer.Close(); err != nil {
			t.Fatal(err)
		}
		return writer.FormDataContentType(), buffer.Bytes()
	}
	contentType, payload := body(original)
	if err := guard.CheckImageEdit(ctx, config, contentType, payload); err != nil {
		t.Fatalf("frozen multipart rejected: %v", err)
	}
	resources.images["source"] = changed
	contentType, payload = body(changed)
	if err := guard.CheckImageEdit(ctx, config, contentType, payload); err == nil {
		t.Fatal("changed payload and changed source bypassed frozen digest")
	}
	if err := db.Model(&model.TeamGenerationCharge{}).Where("id = ?", charge.ID).Update("media_character_proof_hash", "").Error; err != nil {
		t.Fatal(err)
	}
	if err := guard.CheckImageEdit(ctx, config, contentType, payload); err == nil {
		t.Fatal("character input without charge proof was accepted")
	}
	input.TeamCharacterContext = nil
	inputJSON, _ = json.Marshal(input)
	if err := db.Model(&model.Task{}).Where("id = ?", task.ID).Update("input_json", string(inputJSON)).Error; err != nil {
		t.Fatal(err)
	}
	if err := guard.CheckImageEdit(ctx, config, contentType, payload); err != nil {
		t.Fatalf("ordinary team image behavior changed: %v", err)
	}
}
