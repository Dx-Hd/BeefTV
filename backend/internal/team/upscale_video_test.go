package team

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"os"
	"os/exec"
	"path/filepath"
	"testing"

	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
)

func teamUpscaleSyntheticVideo(t *testing.T, duration string) []byte {
	t.Helper()
	ffmpeg, ffprobe := os.Getenv("BEEFTV_IMPORT_SYNTHETIC_FFMPEG"), os.Getenv("BEEFTV_IMPORT_SYNTHETIC_FFPROBE")
	if ffmpeg == "" || ffprobe == "" {
		t.Skip("synthetic media tools are not configured")
	}
	t.Setenv("CANVAS_FFMPEG_PATH", ffmpeg)
	t.Setenv("CANVAS_FFPROBE_PATH", ffprobe)
	path := filepath.Join(t.TempDir(), "video.mp4")
	cmd := exec.Command(ffmpeg, "-v", "error", "-f", "lavfi", "-i", "testsrc2=size=64x64:rate=5:duration="+duration, "-c:v", "libx264", "-pix_fmt", "yuv420p", path)
	if output, err := cmd.CombinedOutput(); err != nil {
		t.Fatalf("generate synthetic video: %v: %s", err, output)
	}
	data, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	return data
}

func TestTeamUpscaleVideoQuoteAdmissionAndReplay(t *testing.T) {
	original := teamUpscaleSyntheticVideo(t, "1.4")
	changed := teamUpscaleSyntheticVideo(t, "1.6")
	g, _, db, group, _, editor, _, binder := upscaleFixture(t)
	binder.data["source"] = original
	if err := db.Model(&model.Resource{}).Where("id = ?", "source").Updates(map[string]any{"kind": "video", "mime_type": "video/mp4", "width": 1, "height": 1, "duration_ms": 23}).Error; err != nil {
		t.Fatal(err)
	}
	raw := `{"id":"canvas","revision":1,"nodes":[{"id":"source-node","type":"video","metadata":{"status":"success","storageKey":"resource:source"}},{"id":"processor","type":"upscale","metadata":{"upscale":{"channelId":"beeftv","scale":2,"video":{"mode":"precision","model":"Proteus"}}}},{"id":"output","type":"video","metadata":{}}],"connections":[{"fromNodeId":"source-node","toNodeId":"processor"},{"fromNodeId":"processor","toNodeId":"output"}]}`
	if err := db.Model(&model.CanvasProject{}).Where("id = ? AND user_id = ?", "canvas", group.ID).Update("payload_json", raw).Error; err != nil {
		t.Fatal(err)
	}
	rate := points.UpscaleRate{MediaType: "video", Mode: "precision", Model: "Proteus", Scale: 2, OutputFormat: "mp4", MaxSourcePixels: 4096, PointsPerUnit: 10, APICostMicros: 300000}
	if _, err := points.New(db).SaveUpscaleRates(0, []points.UpscaleRate{rate}, "owner"); err != nil {
		t.Fatal(err)
	}
	ctx := context.Background()
	quote, err := g.QuoteUpscale(ctx, editor, upscaleTarget())
	if err != nil || quote.Pricing.SourceWidth != 64 || quote.Pricing.SourceHeight != 64 || quote.Pricing.DurationMs != 1400 || quote.Pricing.Points != 14 {
		t.Fatalf("quote did not use actual video facts: %+v, %v", quote, err)
	}
	request := UpscaleRequest{UpscaleTarget: upscaleTarget(), OperationID: "video-op", CanvasRevision: quote.CanvasRevision, RateRevision: quote.Pricing.RateRevision, QuoteHash: quote.QuoteHash}
	binder.data["source"] = changed
	if _, _, err := g.SubmitUpscale(ctx, editor, request); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("changed video accepted against original quote: %v", err)
	}
	binder.data["source"] = original
	charge, replay, err := g.SubmitUpscale(ctx, editor, request)
	if err != nil || replay || charge.Points != 14 {
		t.Fatalf("submit: %+v, %v, %v", charge, replay, err)
	}
	var binding model.TeamUpscaleSubmission
	var task model.Task
	var account model.TeamPointAccount
	if err := db.First(&binding, "task_id = ?", charge.TaskID).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.First(&task, "id = ?", charge.TaskID).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.First(&account, "team_id = ?", group.ID).Error; err != nil {
		t.Fatal(err)
	}
	digest := sha256.Sum256(original)
	var input generation.Input
	if json.Unmarshal([]byte(task.InputJSON), &input) != nil || task.Type != "canvas_video" || input.Mode != "video" || len(input.ReferenceVideos) != 1 || input.ReferenceVideos[0].DurationMs != 1400 || binding.MediaType != "video" || binding.SourceDurationMs != 1400 || binding.SourceSHA256 != hex.EncodeToString(digest[:]) || account.Balance != 86 {
		t.Fatalf("video binding was not frozen: task=%+v binding=%+v account=%+v", task, binding, account)
	}
	binder.data["source"] = nil
	again, replay, err := g.SubmitUpscale(ctx, editor, request)
	if err != nil || !replay || again.ID != charge.ID {
		t.Fatalf("original video operation replay: %+v, %v, %v", again, replay, err)
	}
	if bytes.Equal(original, changed) {
		t.Fatal("synthetic source fixtures unexpectedly matched")
	}
}

func TestTeamUpscaleVideoBatchAtomicAdmission(t *testing.T) {
	original := teamUpscaleSyntheticVideo(t, "1.4")
	changed := teamUpscaleSyntheticVideo(t, "1.6")
	f := makeUpscaleBatchFixture(t)
	f.binder.data["source"] = original
	f.binder.data["source-2"] = original
	if err := f.db.Model(&model.Resource{}).Where("id IN ?", []string{"source", "source-2"}).Updates(map[string]any{"kind": "video", "mime_type": "video/mp4", "size": len(original)}).Error; err != nil {
		t.Fatal(err)
	}
	var document map[string]any
	if err := json.Unmarshal([]byte(f.original), &document); err != nil {
		t.Fatal(err)
	}
	for _, value := range document["nodes"].([]any) {
		node := value.(map[string]any)
		if node["id"] == "processor" {
			settings := node["metadata"].(map[string]any)["upscale"].(map[string]any)
			settings["video"] = map[string]any{"mode": "precision", "model": "Proteus"}
		} else {
			node["type"] = "video"
		}
	}
	raw, err := json.Marshal(document)
	if err != nil {
		t.Fatal(err)
	}
	f.original = string(raw)
	if err := f.db.Model(&model.CanvasProject{}).Where("id = ? AND user_id = ?", "canvas", f.group.ID).Update("payload_json", f.original).Error; err != nil {
		t.Fatal(err)
	}
	rate := points.UpscaleRate{MediaType: "video", Mode: "precision", Model: "Proteus", Scale: 2, OutputFormat: "mp4", MaxSourcePixels: 4096, PointsPerUnit: 10, APICostMicros: 300000}
	if _, err := points.New(f.db).SaveUpscaleRates(0, []points.UpscaleRate{rate}, "owner"); err != nil {
		t.Fatal(err)
	}
	quote, request := f.quote(t)
	if quote.TotalPoints != 28 || len(quote.Items) != 2 || quote.Items[0].Pricing.DurationMs != 1400 || quote.Items[1].Pricing.DurationMs != 1400 {
		t.Fatalf("wrong video batch quote: %+v", quote)
	}
	ctx := context.Background()
	mutating := NewGeneration(f.db, &upscaleBatchMutatingBinder{base: f.binder, mutate: func() { f.binder.data["source-2"] = changed }}, nil)
	if _, err := mutating.SubmitUpscaleBatch(ctx, f.editor, request); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("source changed during video batch accepted: %v", err)
	}
	f.binder.data["source-2"] = original
	f.assertEmpty(t)
	result, err := f.generation.SubmitUpscaleBatch(ctx, f.editor, request)
	if err != nil || result.Replayed || result.Points != 28 || len(result.Charges) != 2 {
		t.Fatalf("video batch admission: %+v, %v", result, err)
	}
	for _, charge := range result.Charges {
		var binding model.TeamUpscaleSubmission
		var task model.Task
		if f.db.First(&binding, "task_id = ?", charge.TaskID).Error != nil || f.db.First(&task, "id = ?", charge.TaskID).Error != nil || binding.MediaType != "video" || binding.SourceDurationMs != 1400 || task.Type != "canvas_video" || charge.Points != 14 {
			t.Fatalf("invalid video batch binding: %+v task=%s", binding, task.Type)
		}
	}
	f.binder.data["source"], f.binder.data["source-2"] = nil, nil
	replayed, err := f.generation.SubmitUpscaleBatch(ctx, f.editor, request)
	if err != nil || !replayed.Replayed || len(replayed.Charges) != 2 || replayed.Charges[0].ID != result.Charges[0].ID || replayed.Charges[1].ID != result.Charges[1].ID {
		t.Fatalf("video batch replay failed: %+v, %v", replayed, err)
	}
}
