package taskdelivery

import (
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"image"
	"image/color"
	"image/png"
	"io"
	"testing"

	"infinite-canvas/backend/internal/asset"
	"infinite-canvas/backend/internal/emotion"
	"infinite-canvas/backend/internal/model"
	localtask "infinite-canvas/backend/internal/task"
)

type failingEmotionMedia struct {
	err      error
	identity string
}

func (m *failingEmotionMedia) PersistRemoteArtifact(string, string, string, string) (*model.Resource, error) {
	return nil, errors.New("unexpected remote download")
}

func (m *failingEmotionMedia) CompositeEmotionArtifact(userID, generatedID, identity string, _ emotion.Spec) (*model.Resource, error) {
	m.identity = identity
	if m.err != nil {
		return nil, m.err
	}
	return &model.Resource{ID: "combined", UserID: userID, Kind: "image", Status: model.ResourceStatusReady}, nil
}

type noCommitStore struct {
	Store
	transactions int
}

func (s *noCommitStore) GenerationOutputResults(string) ([]model.Result, error) { return nil, nil }
func (s *noCommitStore) WithTx(func(Store) error) error {
	s.transactions++
	return errors.New("unexpected commit")
}

func TestEmotionDeliveryDoesNotPublishCropOnCompositionFailure(t *testing.T) {
	store := &noCommitStore{}
	media := &failingEmotionMedia{err: errors.New("source unavailable")}
	deliverer := New(store, media)
	task := model.Task{ID: "fixture", UserID: "team", Type: "canvas_image", Status: model.TaskStatusSucceeded,
		InputJSON:  `{"metadata":{"emotionComposite":{"sourceResourceId":"original","sourceSha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","sourceBytes":100,"sourceWidth":8,"sourceHeight":8,"editRegion":{"x":1,"y":1,"width":6,"height":6},"faceBox":{"x":2,"y":2,"width":4,"height":4}}}}`,
		ResultJSON: `{"images":[{"resourceId":"crop"}]}`,
	}
	if err := deliverer.Deliver(task); err == nil {
		t.Fatal("failed composition was accepted")
	}
	if store.transactions != 0 {
		t.Fatal("crop was passed to durable delivery")
	}
	if media.identity != "fixture:0:emotion" {
		t.Fatalf("unexpected recovery identity: %q", media.identity)
	}
	media.err = nil
	spec, err := emotionSpec(task)
	if err != nil {
		t.Fatal(err)
	}
	outputs := []localtask.CanonicalOutput{{OutputIndex: 0, MediaType: "image", ResourceID: "crop"}}
	if err := deliverer.compositeEmotion(task, spec, outputs); err != nil {
		t.Fatal(err)
	}
	if outputs[0].ResourceID != "combined" || outputs[0].ProviderArtifactRef != "resource:combined" {
		t.Fatalf("not the final image: %+v", outputs[0])
	}
}

func TestEmotionCompositeResourceRecoveryAndOwnership(t *testing.T) {
	_, resources, _, _, _ := newIngestHarness(t, ingestNopQuota{})
	makeImage := func(c color.NRGBA) []byte {
		picture := image.NewNRGBA(image.Rect(0, 0, 8, 8))
		for y := 0; y < 8; y++ {
			for x := 0; x < 8; x++ {
				picture.SetNRGBA(x, y, c)
			}
		}
		var data bytes.Buffer
		if err := png.Encode(&data, picture); err != nil {
			t.Fatal(err)
		}
		return data.Bytes()
	}
	save := func(userID, identity string, data []byte) *model.Resource {
		resource, err := resources.RecoverOwned(userID, identity, func() (asset.RecoveredArtifact, error) {
			return asset.RecoveredArtifact{Kind: "image", FileName: "fixture.png", MimeType: "image/png", Size: int64(len(data)), Width: 8, Height: 8, Body: bytes.NewReader(data)}, nil
		})
		if err != nil {
			t.Fatal(err)
		}
		return resource
	}
	sourceBytes := makeImage(color.NRGBA{R: 30, A: 255})
	source := save("team-a", "fixture-source", sourceBytes)
	generated := save("team-a", "fixture-generated", makeImage(color.NRGBA{G: 200, A: 255}))
	digest := sha256.Sum256(sourceBytes)
	spec := emotion.Spec{SourceResourceID: source.ID, SourceSHA256: hex.EncodeToString(digest[:]), SourceBytes: int64(len(sourceBytes)), SourceWidth: 8, SourceHeight: 8, Region: emotion.Rectangle{X: 1, Y: 1, Width: 6, Height: 6}, Face: emotion.Rectangle{X: 2, Y: 2, Width: 4, Height: 4}}
	deps := localtask.DeliveryMediaDeps{Resources: resources}
	result, err := localtask.CompositeEmotionArtifact(deps, "team-a", generated.ID, "task:0:emotion", spec)
	if err != nil {
		t.Fatal(err)
	}
	_, body, err := resources.Open("team-a", result.ID)
	if err != nil {
		t.Fatal(err)
	}
	combined, err := io.ReadAll(body)
	_ = body.Close()
	if err != nil {
		t.Fatal(err)
	}
	picture, err := png.Decode(bytes.NewReader(combined))
	if err != nil {
		t.Fatal(err)
	}
	outside := color.NRGBAModel.Convert(picture.At(0, 0)).(color.NRGBA)
	inside := color.NRGBAModel.Convert(picture.At(4, 4)).(color.NRGBA)
	if outside.R != 30 || inside.G <= outside.G {
		t.Fatalf("unexpected pixels outside=%v inside=%v", outside, inside)
	}
	again, err := localtask.CompositeEmotionArtifact(deps, "team-a", "missing-crop", "task:0:emotion", spec)
	if err != nil || again.ID != result.ID {
		t.Fatalf("original result not recovered: %+v %v", again, err)
	}
	if _, err := localtask.CompositeEmotionArtifact(deps, "team-b", generated.ID, "task:0:emotion", spec); err == nil {
		t.Fatal("other team used the original resources")
	}
}

func TestEmotionDeliveryRejectsInvalidSpecification(t *testing.T) {
	for _, input := range []string{
		`{"metadata":{"emotionComposite":null}}`,
		`{"metadata":{"emotionComposite":{"sourceResourceId":"other","sourceSha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","sourceBytes":100,"sourceWidth":8,"sourceHeight":8,"editRegion":{"x":1,"y":1,"width":6,"height":6},"faceBox":{"x":0,"y":0,"width":4,"height":4}}}}`,
	} {
		task := model.Task{Type: "canvas_image", InputJSON: input}
		if _, err := emotionSpec(task); err == nil {
			t.Fatalf("accepted invalid specification: %s", input)
		}
	}
}
