package team

import (
	"bytes"
	"encoding/binary"
	"encoding/json"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"testing"

	"infinite-canvas/backend/internal/asset"
	"infinite-canvas/backend/internal/mediainspect"
	"infinite-canvas/backend/internal/model"
)

func testCanvasImportMP4Box(name string, body []byte) []byte {
	box := make([]byte, 8+len(body))
	binary.BigEndian.PutUint32(box[:4], uint32(len(box)))
	copy(box[4:8], name)
	copy(box[8:], body)
	return box
}

func TestCanvasImportVideoContainerSyntheticMedia(t *testing.T) {
	ffmpeg := os.Getenv("BEEFTV_IMPORT_SYNTHETIC_FFMPEG")
	if ffmpeg == "" {
		t.Skip("synthetic fixture generator is not configured")
	}
	for _, item := range []struct{ name, codec, mime string }{
		{"sample.mp4", "libx264", "video/mp4"},
		{"sample.webm", "libvpx-vp9", "video/webm"},
	} {
		t.Run(item.name, func(t *testing.T) {
			file := filepath.Join(t.TempDir(), item.name)
			cmd := exec.Command(ffmpeg, "-v", "error", "-f", "lavfi", "-i", "testsrc2=size=64x64:rate=5:duration=1", "-c:v", item.codec, "-pix_fmt", "yuv420p", file)
			if output, err := cmd.CombinedOutput(); err != nil {
				t.Fatalf("generate synthetic video: %v: %s", err, output)
			}
			data, err := os.ReadFile(file)
			if err != nil {
				t.Fatal(err)
			}
			if !mediainspect.VideoContainerComplete(data, item.mime) {
				t.Fatal("rejected complete synthetic container")
			}
			for _, removed := range []int{1, 8, 32, 100} {
				if len(data) > removed && mediainspect.VideoContainerComplete(data[:len(data)-removed], item.mime) {
					t.Fatalf("accepted synthetic container truncated by %d bytes", removed)
				}
			}
		})
	}
}

func TestCanvasImportVideoDecoderSyntheticMedia(t *testing.T) {
	ffmpeg := os.Getenv("BEEFTV_IMPORT_SYNTHETIC_FFMPEG")
	ffprobe := os.Getenv("BEEFTV_IMPORT_SYNTHETIC_FFPROBE")
	if ffmpeg == "" || ffprobe == "" {
		t.Skip("synthetic media tools are not configured")
	}
	t.Setenv("CANVAS_FFMPEG_PATH", ffmpeg)
	t.Setenv("CANVAS_FFPROBE_PATH", ffprobe)
	for _, item := range []struct{ name, codec, mime string }{
		{"sample.mp4", "libx264", "video/mp4"},
		{"sample.webm", "libvpx-vp9", "video/webm"},
	} {
		t.Run(item.name, func(t *testing.T) {
			file := filepath.Join(t.TempDir(), item.name)
			cmd := exec.Command(ffmpeg, "-v", "error", "-f", "lavfi", "-i", "testsrc2=size=64x64:rate=5:duration=1", "-c:v", item.codec, "-pix_fmt", "yuv420p", file)
			if output, err := cmd.CombinedOutput(); err != nil {
				t.Fatalf("generate synthetic video: %v: %s", err, output)
			}
			data, err := os.ReadFile(file)
			if err != nil {
				t.Fatal(err)
			}
			video, err := validateCanvasImportVideo(data, item.mime)
			if err != nil || video.Kind != "video" || video.Width != 64 || video.Height != 64 || video.DurationMs != 1000 {
				t.Fatalf("valid synthetic media: %+v, %v", video, err)
			}
			for _, removed := range []int{1, 8, 32, 100} {
				if _, err := validateCanvasImportVideo(data[:len(data)-removed], item.mime); err == nil {
					t.Fatalf("accepted truncated video: %d bytes", removed)
				}
			}
			wrong := "video/mp4"
			if item.mime == wrong {
				wrong = "video/webm"
			}
			if _, err := validateCanvasImportVideo(data, wrong); err == nil {
				t.Fatal("accepted wrong MIME type")
			}
			manifest := fmt.Sprintf(`{"app":"infinite-canvas","version":4,"exportedAt":"fixture","projects":[{"project":{"id":"old","title":"fixture","nodes":[{"id":"video","type":"video","metadata":{"storageKey":"video:source","content":"blob:expired","durationMs":999999,"naturalWidth":999}}],"connections":[]},"files":[{"storageKey":"video:source","path":"video.bin","mimeType":%q,"bytes":%d}]}]}`, item.mime, len(data))
			archive := testCanvasImportArchive(t, [2]string{"projects.json", manifest}, [2]string{"video.bin", string(data)})
			prepared, err := openTeamCanvasImportArchive(archive)
			if err != nil {
				t.Fatalf("open personal video archive: %v", err)
			}
			projection, err := projectCanvasImport(prepared, []asset.CanvasImportStageItem{{Resource: model.Resource{ID: "fresh-video"}}})
			if err != nil {
				t.Fatalf("project personal video archive: %v", err)
			}
			nodes := projection.projects[0].value["nodes"].([]any)
			metadata := nodes[0].(map[string]any)["metadata"].(map[string]any)
			if metadata["storageKey"] != "resource:fresh-video" || metadata["content"] != "/api/team/resources/fresh-video/file" || metadata["durationMs"] != int64(1000) || metadata["naturalWidth"] != 64 || metadata["hasAudio"] != false {
				raw, _ := json.Marshal(metadata)
				t.Fatalf("invalid projected video metadata: %s", raw)
			}
		})
	}
}

func TestCanvasImportVideoContainerBoundaries(t *testing.T) {
	mp4 := bytes.Join([][]byte{
		testCanvasImportMP4Box("ftyp", []byte("isom\x00\x00\x00\x00")),
		testCanvasImportMP4Box("mdat", []byte("synthetic video bytes")),
		testCanvasImportMP4Box("moov", []byte("synthetic metadata")),
	}, nil)
	// EBML header (DocType=webm), finite segment, finite cluster.
	webm := []byte{0x1a, 0x45, 0xdf, 0xa3, 0x87, 0x42, 0x82, 0x84, 'w', 'e', 'b', 'm',
		0x18, 0x53, 0x80, 0x67, 0x89, 0x1f, 0x43, 0xb6, 0x75, 0x84, 1, 2, 3, 4}
	for _, item := range []struct {
		name string
		mime string
		data []byte
	}{
		{"mp4", "video/mp4", mp4},
		{"webm", "video/webm", webm},
	} {
		t.Run(item.name, func(t *testing.T) {
			if !mediainspect.VideoContainerComplete(item.data, item.mime) {
				t.Fatal("rejected complete structural fixture")
			}
			for n := 0; n < len(item.data); n++ {
				if mediainspect.VideoContainerComplete(item.data[:n], item.mime) {
					t.Fatalf("accepted truncation at byte %d of %d", n, len(item.data))
				}
			}
			if mediainspect.VideoContainerComplete(append(append([]byte(nil), item.data...), 1), item.mime) {
				t.Fatal("accepted trailing incomplete container data")
			}
		})
	}
	if mediainspect.VideoContainerComplete(mp4, "video/webm") || mediainspect.VideoContainerComplete(webm, "video/mp4") {
		t.Fatal("accepted a mismatched container")
	}
	unknownMP4 := append([]byte(nil), mp4...)
	binary.BigEndian.PutUint32(unknownMP4[16:20], 0)
	if mediainspect.VideoContainerComplete(unknownMP4, "video/mp4") {
		t.Fatal("accepted MP4 box with unknown end")
	}
	unknownWebM := append([]byte(nil), webm...)
	unknownWebM[16] = 0xff
	if mediainspect.VideoContainerComplete(unknownWebM, "video/webm") {
		t.Fatal("accepted WebM segment with unknown end")
	}
}
