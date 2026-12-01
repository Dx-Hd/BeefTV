package main

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/binary"
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"testing"
)

func TestDesktopTeamVideoSave(t *testing.T) {
	const minimum = 100 << 20
	fixturePath := filepath.Join("..", "..", "..", "web", "public", "welcome", "charge", "sequence.mp4")
	source := filepath.Join(t.TempDir(), "input.mp4")
	if ffmpeg, err := exec.LookPath("ffmpeg"); err == nil {
		// Remux repeated playable frames so the full transfer contains real media.
		if out, err := exec.Command(ffmpeg, "-v", "error", "-stream_loop", "76", "-i", fixturePath, "-c", "copy", source).CombinedOutput(); err != nil {
			t.Fatalf("fixture remux: %s %v", out, err)
		}
	} else {
		fixture, err := os.ReadFile(fixturePath)
		if err != nil {
			t.Fatal(err)
		}
		padding := minimum - len(fixture)
		if padding <= 8 {
			t.Fatal("fixture too large")
		}
		header := make([]byte, 8)
		binary.BigEndian.PutUint32(header, uint32(padding))
		copy(header[4:], "free")
		if err := os.WriteFile(source, append(fixture, header...), 0600); err != nil {
			t.Fatal(err)
		}
		if err := os.Truncate(source, minimum); err != nil {
			t.Fatal(err)
		}
	}
	info, err := os.Stat(source)
	if err != nil {
		t.Fatal(err)
	}
	size := info.Size()
	if size < minimum {
		t.Fatalf("fixture only %d bytes", size)
	}
	t.Logf("export fixture %.2f MiB", float64(size)/(1<<20))
	destination := filepath.Join(t.TempDir(), "chosen.mp4")
	app := newDesktopApp(t.TempDir())
	app.wailsCtx = context.Background()
	app.chooseSavePath = func(context.Context, string) (string, error) { return destination, nil }
	request := func(ctx context.Context, body io.Reader, length int64) *httptest.ResponseRecorder {
		req := httptest.NewRequest(http.MethodPost, "/__desktop/save-video", body).WithContext(ctx)
		req.Header.Set("Content-Type", "video/mp4")
		req.Header.Set("X-BeefTV-Video-Save", "desktop-test-export-1")
		req.Header.Set("X-BeefTV-Video-Name", "export.mp4")
		req.Header.Set("X-BeefTV-Video-Size", strconv.FormatInt(length, 10))
		response := httptest.NewRecorder()
		desktopAssetHandler{app: app}.ServeHTTP(response, req)
		return response
	}
	input, err := os.Open(source)
	if err != nil {
		t.Fatal(err)
	}
	defer input.Close()
	original := sha256.New()
	reply := request(context.Background(), io.TeeReader(input, original), size)
	if reply.Code != 200 {
		t.Fatalf("save: %s", reply.Body)
	}
	file, err := os.Open(destination)
	if err != nil {
		t.Fatal(err)
	}
	copied := sha256.New()
	written, err := io.Copy(copied, file)
	file.Close()
	if err != nil || written != size || !bytes.Equal(copied.Sum(nil), original.Sum(nil)) {
		t.Fatal("incomplete or changed video")
	}
	if probe, err := exec.LookPath("ffprobe"); err == nil {
		args := []string{"-v", "error", "-select_streams", "v:0", "-show_entries", "stream=codec_name,duration", "-of", "csv=p=0"}
		before, err := exec.Command(probe, append(args, source)...).Output()
		if err != nil || len(bytes.TrimSpace(before)) == 0 {
			t.Fatalf("input probe: %s %v", before, err)
		}
		after, err := exec.Command(probe, append(args, destination)...).Output()
		t.Logf("saved video %s", bytes.TrimSpace(after))
		if err != nil || !bytes.Equal(before, after) {
			t.Fatalf("saved probe: %s %v", after, err)
		}
		if decoder, err := exec.LookPath("ffmpeg"); err == nil {
			if output, err := exec.Command(decoder, "-v", "error", "-i", destination, "-frames:v", "1", "-f", "null", "-").CombinedOutput(); err != nil {
				t.Fatalf("decode: %s %v", output, err)
			}
		}
	}
	if err := os.WriteFile(destination, []byte("keep"), 0600); err != nil {
		t.Fatal(err)
	}
	if response := request(context.Background(), io.LimitReader(bytes.NewReader([]byte("short")), 5), size); response.Code == 200 {
		t.Fatal("truncated body committed")
	}
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	if response := request(ctx, bytes.NewReader([]byte("abc")), 3); response.Code == 200 {
		t.Fatal("cancelled request committed")
	}
	// Wails does not cancel its Go request when the WebView is closed. Send
	// the same explicit cancellation that the renderer issues on pagehide.
	reading := make(chan struct{})
	release := make(chan struct{})
	app.chooseSavePath = func(context.Context, string) (string, error) { close(reading); <-release; return destination, nil }
	finished := make(chan *httptest.ResponseRecorder, 1)
	go func() { finished <- request(context.Background(), bytes.NewReader([]byte("abc")), 3) }()
	<-reading
	abort := httptest.NewRequest(http.MethodPost, "/__desktop/cancel-video-save", nil)
	abort.Header.Set("X-BeefTV-Video-Save", "desktop-test-export-1")
	cancelled := httptest.NewRecorder()
	desktopAssetHandler{app: app}.ServeHTTP(cancelled, abort)
	close(release)
	if cancelled.Code != http.StatusNoContent || (<-finished).Code == 200 {
		t.Fatal("WebView cancellation ignored")
	}
	app.chooseSavePath = func(context.Context, string) (string, error) { return "", nil }
	reply = request(context.Background(), bytes.NewReader([]byte("abc")), 3)
	var result struct {
		Saved *bool `json:"saved"`
	}
	if reply.Code != 200 || json.Unmarshal(reply.Body.Bytes(), &result) != nil || result.Saved == nil || *result.Saved {
		t.Fatal("cancelled dialog claimed success")
	}
	kept, err := os.ReadFile(destination)
	if err != nil || string(kept) != "keep" {
		t.Fatal("existing destination changed")
	}
}
