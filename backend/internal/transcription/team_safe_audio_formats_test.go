package transcription

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/json"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"testing"
	"time"
)

type teamAudioFormatFixture struct {
	Name      string `json:"name"`
	MIME      string `json:"mime"`
	Format    string `json:"format"`
	SourceSHA string `json:"sourceSha"`
	AudioSHA  string `json:"audioSha"`
	Samples   int64  `json:"samples"`
}

func TestTeamCloudCommonAudioVideoFormats(t *testing.T) {
	if os.Getenv("RUN_TEAM_TRANSCRIPTION_FORMATS") != "1" {
		t.Skip("set RUN_TEAM_TRANSCRIPTION_FORMATS=1 for the isolated WASM and sandbox fixtures")
	}
	if runtime.GOOS != "windows" && runtime.GOOS != "linux" {
		t.Skip("this platform does not have a restricted decoder")
	}
	dir := t.TempDir()
	webDir, err := filepath.Abs(filepath.Join("..", "..", "..", "web"))
	if err != nil {
		t.Fatal(err)
	}
	generate := exec.Command("node", "test/fixtures/team-transcription-ffmpeg-wasm.mjs", dir)
	generate.Dir = webDir
	if output, err := generate.CombinedOutput(); err != nil {
		t.Fatalf("generate isolated media: %v\n%s", err, output)
	}
	manifest, err := os.ReadFile(filepath.Join(dir, "manifest.json"))
	if err != nil {
		t.Fatal(err)
	}
	var fixtures []teamAudioFormatFixture
	if err := json.Unmarshal(manifest, &fixtures); err != nil || len(fixtures) < 9 {
		t.Fatalf("invalid format fixture manifest: %v", err)
	}
	node, err := exec.LookPath("node")
	if err != nil {
		t.Fatal(err)
	}
	wrapper := filepath.Join(webDir, "test", "fixtures", "team-transcription-ffmpeg-wasm-decoder.cjs")
	for _, fixture := range fixtures {
		if fixture.Name != "voice.mp3" && fixture.Name != "scene.mp4" && fixture.Name != "scene.webm" {
			continue
		}
		content, err := os.ReadFile(filepath.Join(dir, fixture.Name))
		if err != nil {
			t.Fatal(err)
		}
		var decoded teamCloudLimitedBuffer
		ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
		err = runTeamCloudDecoder(ctx, node, append([]string{wrapper}, teamCloudDecoderArgs(fixture.Format)...), bytes.NewReader(content), &decoded, dir)
		cancel()
		digest := sha256.Sum256(decoded.Bytes())
		if err != nil || fmt.Sprintf("%x", digest) != fixture.AudioSHA || int64(decoded.Len()/2) != fixture.Samples {
			t.Fatalf("restricted WASM decoder %s: samples=%d err=%v", fixture.Name, decoded.Len()/2, err)
		}
	}
	fakeSource := filepath.Join(dir, "fake_decoder.go")
	fake := filepath.Join(dir, "fake_decoder")
	goName := "go"
	if runtime.GOOS == "windows" {
		fake += ".exe"
		goName += ".exe"
	}
	build := exec.Command(filepath.Join(runtime.GOROOT(), "bin", goName), "build", "-o", fake, fakeSource)
	build.Dir = dir
	build.Env = append(os.Environ(), "GOTOOLCHAIN=local", "GOWORK=off", "GOENV=off", "GOPROXY=off", "CGO_ENABLED=0")
	if output, err := build.CombinedOutput(); err != nil {
		t.Fatalf("build isolated decoder: %v\n%s", err, output)
	}
	t.Setenv("CANVAS_FFMPEG_PATH", fake)
	for _, fixture := range fixtures {
		t.Run(fixture.Name, func(t *testing.T) {
			content, err := os.ReadFile(filepath.Join(dir, fixture.Name))
			if err != nil {
				t.Fatal(err)
			}
			ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
			defer cancel()
			result, err := DecodeTeamCloudAudio(ctx, bytes.NewReader(content), fixture.MIME, int64(len(content)))
			if err != nil || result.SourceSHA256 != fixture.SourceSHA || result.AudioSHA256 != fixture.AudioSHA || result.Samples != fixture.Samples {
				t.Fatalf("incorrect decoded fingerprint or duration: %#v %v", result.Samples, err)
			}
			audioSHA, samples, err := TeamCloudWAVFingerprint(result.WAV)
			if err != nil || audioSHA != fixture.AudioSHA || samples != fixture.Samples {
				t.Fatal("canonical request differs from decoded audio", err)
			}
			aliases := map[string][]string{"voice.mp3": {"audio/x-mpeg"}, "voice.m4a": {"audio/m4a"}}
			for _, alias := range aliases[fixture.Name] {
				aliased, err := DecodeTeamCloudAudio(ctx, bytes.NewReader(content), alias, int64(len(content)))
				if err != nil || aliased.SourceSHA256 != fixture.SourceSHA || aliased.AudioSHA256 != fixture.AudioSHA || aliased.Samples != fixture.Samples {
					t.Fatalf("incorrect decoded fingerprint or duration for %s: %v", alias, err)
				}
			}
			content[len(content)-1] ^= 1
			if _, err := DecodeTeamCloudAudio(ctx, bytes.NewReader(content), fixture.MIME, int64(len(content))); err == nil {
				t.Fatal("changed media content was accepted by the fixture decoder")
			}
		})
	}
	oversize := []byte("fixture-oversize")
	if _, err := DecodeTeamCloudAudio(context.Background(), bytes.NewReader(oversize), "audio/mpeg", int64(len(oversize))); err == nil {
		t.Fatal("decoder output exceeding the limit was accepted")
	}
}
