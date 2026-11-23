package generation

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/base64"
	"encoding/binary"
	"encoding/hex"
	"errors"
	"hash/crc32"
	"image"
	"image/color"
	"image/jpeg"
	"image/png"
	"os"
	"os/exec"
	"path/filepath"
	"testing"
)

func teamUpscalePNG(t *testing.T) []byte {
	t.Helper()
	img := image.NewNRGBA(image.Rect(0, 0, 3, 2))
	img.Set(1, 1, color.NRGBA{R: 1, G: 9, B: 17, A: 255})
	var data bytes.Buffer
	if err := png.Encode(&data, img); err != nil {
		t.Fatal(err)
	}
	return data.Bytes()
}

func TestTeamUpscaleSourceFullyDecodesActualStaticImage(t *testing.T) {
	data := teamUpscalePNG(t)
	facts, err := InspectTeamUpscaleSource(context.Background(), "image", "image/png", bytes.NewReader(data))
	if err != nil || facts.Width != 3 || facts.Height != 2 || facts.Size != int64(len(data)) || len(facts.SHA256) != 64 {
		t.Fatalf("actual image facts: %+v %v", facts, err)
	}
	truncated := data[:len(data)-1]
	if _, err := InspectTeamUpscaleSource(context.Background(), "image", "image/png", bytes.NewReader(truncated)); !errors.Is(err, ErrTeamUpscaleSource) {
		t.Fatalf("truncated PNG accepted: %v", err)
	}
	appended := append(append([]byte{}, data...), 1)
	if _, err := InspectTeamUpscaleSource(context.Background(), "image", "image/png", bytes.NewReader(appended)); !errors.Is(err, ErrTeamUpscaleSource) {
		t.Fatalf("trailing bytes accepted: %v", err)
	}
	invalidData := append([]byte{}, data...)
	for offset := 8; offset+12 <= len(invalidData); {
		length := int(binary.BigEndian.Uint32(invalidData[offset : offset+4]))
		end := offset + 12 + length
		if string(invalidData[offset+4:offset+8]) == "IDAT" && length > 2 {
			invalidData[offset+8] ^= 0xff
			binary.BigEndian.PutUint32(invalidData[end-4:end], crc32.ChecksumIEEE(invalidData[offset+4:end-4]))
			break
		}
		offset = end
	}
	if _, err := InspectTeamUpscaleSource(context.Background(), "image", "image/png", bytes.NewReader(invalidData)); !errors.Is(err, ErrTeamUpscaleSource) {
		t.Fatalf("PNG with valid chunk CRC but corrupt compressed data accepted: %v", err)
	}
}

func TestTeamUpscaleSourceInspectsVideoBytes(t *testing.T) {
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
			path := filepath.Join(t.TempDir(), item.name)
			cmd := exec.Command(ffmpeg, "-v", "error", "-f", "lavfi", "-i", "testsrc2=size=64x64:rate=5:duration=1", "-c:v", item.codec, "-pix_fmt", "yuv420p", path)
			if output, err := cmd.CombinedOutput(); err != nil {
				t.Fatalf("generate synthetic video: %v: %s", err, output)
			}
			data, err := os.ReadFile(path)
			if err != nil {
				t.Fatal(err)
			}
			facts, err := InspectTeamUpscaleSource(context.Background(), "video", item.mime, bytes.NewReader(data))
			digest := sha256.Sum256(data)
			if err != nil || facts.Width != 64 || facts.Height != 64 || facts.DurationMs != 1000 || facts.Size != int64(len(data)) || facts.SHA256 != hex.EncodeToString(digest[:]) {
				t.Fatalf("video facts: %+v, %v", facts, err)
			}
			if _, err := InspectTeamUpscaleSource(context.Background(), "video", item.mime, bytes.NewReader(data[:len(data)-1])); !errors.Is(err, ErrTeamUpscaleSource) {
				t.Fatalf("truncated video accepted: %v", err)
			}
		})
	}
}

func teamUpscaleJPEG(t *testing.T) []byte {
	t.Helper()
	img := image.NewNRGBA(image.Rect(0, 0, 3, 2))
	img.Set(1, 1, color.NRGBA{R: 221, G: 31, B: 17, A: 255})
	var data bytes.Buffer
	if err := jpeg.Encode(&data, img, &jpeg.Options{Quality: 85}); err != nil {
		t.Fatal(err)
	}
	return data.Bytes()
}

func teamUpscaleWebP(t *testing.T) []byte {
	t.Helper()
	data, err := base64.StdEncoding.DecodeString("UklGRjoAAABXRUJQVlA4IC4AAADQAQCdASoDAAIAAUAmJaACdLoB+AADsAD+6Wkf+YJX5Budf/2ln60P60P+XAAA")
	if err != nil {
		t.Fatal(err)
	}
	return data
}

func teamUpscaleWebPChunk(name string, body []byte) []byte {
	chunk := make([]byte, 8+len(body)+len(body)%2)
	copy(chunk[:4], name)
	binary.LittleEndian.PutUint32(chunk[4:8], uint32(len(body)))
	copy(chunk[8:], body)
	return chunk
}

func teamUpscaleExtendedWebP(simple []byte) []byte {
	header := teamUpscaleWebPChunk("VP8X", []byte{0x20, 0, 0, 0, 2, 0, 0, 1, 0, 0})
	profile := teamUpscaleWebPChunk("ICCP", []byte("fixture-profile"))
	data := append(append(append([]byte{}, simple[:12]...), header...), profile...)
	data = append(data, simple[12:]...)
	binary.LittleEndian.PutUint32(data[4:8], uint32(len(data)-8))
	return data
}

func TestTeamUpscaleSourceFullyDecodesJPEGAndWebP(t *testing.T) {
	jpegData := teamUpscaleJPEG(t)
	withEXIF := append(append(append([]byte{}, jpegData[:2]...), []byte{0xff, 0xe1, 0, 8, 'E', 'x', 'i', 'f', 0, 0}...), jpegData[2:]...)
	webpData := teamUpscaleWebP(t)
	alpha, err := base64.StdEncoding.DecodeString("UklGRmQAAABXRUJQVlA4WAoAAAAQAAAAAgAAAQAAQUxQSAcAAAAAgIAAgIAAAFZQOCA2AAAA0AEAnQEqAwACAAFAJiWYAnRHAGSAA1AA/vKpffw2DyC1gg8h94f80RTO6Ex6Z/5oimd0AAAA")
	if err != nil {
		t.Fatal(err)
	}
	lossless, err := base64.StdEncoding.DecodeString("UklGRhwAAABXRUJQVlA4TA8AAAAvA0AAAAcQ9Y/+ByKi/wEA")
	if err != nil {
		t.Fatal(err)
	}
	for name, item := range map[string]struct {
		mime          string
		data          []byte
		width, height int64
	}{
		"jpeg":           {"image/jpeg", jpegData, 3, 2},
		"jpeg-with-exif": {"image/jpeg", withEXIF, 3, 2},
		"webp":           {"image/webp", webpData, 3, 2},
		"webp-with-icc":  {"image/webp", teamUpscaleExtendedWebP(webpData), 3, 2},
		"webp-alpha":     {"image/webp", alpha, 3, 2},
		"webp-lossless":  {"image/webp", lossless, 4, 2},
	} {
		t.Run(name, func(t *testing.T) {
			facts, err := InspectTeamUpscaleSource(context.Background(), "image", item.mime, bytes.NewReader(item.data))
			digest := sha256.Sum256(item.data)
			if err != nil || facts.Width != item.width || facts.Height != item.height || facts.Size != int64(len(item.data)) || facts.MIME != item.mime || facts.SHA256 != hex.EncodeToString(digest[:]) {
				t.Fatalf("actual decoded source: %+v %v", facts, err)
			}
			for _, invalid := range [][]byte{item.data[:len(item.data)-1], append(append([]byte{}, item.data...), 0)} {
				if _, err := InspectTeamUpscaleSource(context.Background(), "image", item.mime, bytes.NewReader(invalid)); !errors.Is(err, ErrTeamUpscaleSource) {
					t.Fatalf("incomplete or appended source accepted: %v", err)
				}
			}
		})
	}
}

func TestTeamUpscaleSourceRejectsAmbiguousJPEGAndWebP(t *testing.T) {
	jpegData := teamUpscaleJPEG(t)
	progressive := append([]byte{}, jpegData...)
	frame := bytes.Index(progressive, []byte{0xff, 0xc0})
	if frame < 0 {
		t.Fatal("fixture has no baseline frame")
	}
	progressive[frame+1] = 0xc2
	oversized := append([]byte{}, jpegData...)
	binary.BigEndian.PutUint16(oversized[frame+7:frame+9], 4097)
	scan := bytes.Index(jpegData, []byte{0xff, 0xda})
	if scan < 0 {
		t.Fatal("fixture has no image scan")
	}
	scanData := scan + 2 + int(binary.BigEndian.Uint16(jpegData[scan+2:scan+4]))
	corrupt := append(append([]byte{}, jpegData[:scanData+(len(jpegData)-2-scanData)/2]...), 0xff, 0xd9)
	webpData := teamUpscaleWebP(t)
	animated := teamUpscaleExtendedWebP(webpData)
	animated[20] |= 2
	badSize := teamUpscaleExtendedWebP(webpData)
	badSize[24] = 3
	duplicate := append(append([]byte{}, webpData...), webpData[12:]...)
	binary.LittleEndian.PutUint32(duplicate[4:8], uint32(len(duplicate)-8))
	for name, item := range map[string]struct {
		mime string
		data []byte
	}{
		"progressive-jpeg":  {"image/jpeg", progressive},
		"oversized-jpeg":    {"image/jpeg", oversized},
		"truncated-scan":    {"image/jpeg", corrupt},
		"two-jpegs":         {"image/jpeg", append(append([]byte{}, jpegData...), jpegData...)},
		"animated-webp":     {"image/webp", animated},
		"wrong-webp-canvas": {"image/webp", badSize},
		"two-webp-images":   {"image/webp", duplicate},
		"jpeg-as-webp":      {"image/webp", jpegData},
		"webp-as-jpeg":      {"image/jpeg", webpData},
	} {
		t.Run(name, func(t *testing.T) {
			if _, err := InspectTeamUpscaleSource(context.Background(), "image", item.mime, bytes.NewReader(item.data)); !errors.Is(err, ErrTeamUpscaleSource) {
				t.Fatalf("ambiguous source accepted: %v", err)
			}
		})
	}
}

func TestTeamUpscaleSourceRejectsAnimationVideoAndForgedMetadata(t *testing.T) {
	data := teamUpscalePNG(t)
	animation := make([]byte, 20)
	binary.BigEndian.PutUint32(animation[:4], 8)
	copy(animation[4:8], "acTL")
	binary.BigEndian.PutUint32(animation[8:12], 1)
	binary.BigEndian.PutUint32(animation[16:20], crc32.ChecksumIEEE(animation[4:16]))
	animated := append(append(append([]byte{}, data[:33]...), animation...), data[33:]...)
	for _, tc := range []struct {
		kind, mime string
		data       []byte
	}{
		{"image", "image/png", animated},
		{"image", "image/jpeg", data},
		{"video", "video/mp4", data},
		{"video", "video/mp4", []byte("forged dimensions and duration")},
	} {
		if _, err := InspectTeamUpscaleSource(context.Background(), tc.kind, tc.mime, bytes.NewReader(tc.data)); !errors.Is(err, ErrTeamUpscaleSource) {
			t.Fatalf("unverified source accepted: %s %s %v", tc.kind, tc.mime, err)
		}
	}
}
