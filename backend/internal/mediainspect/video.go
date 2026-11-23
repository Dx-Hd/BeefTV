package mediainspect

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"math"
	"os"
	"strconv"
	"strings"
	"time"

	"infinite-canvas/backend/internal/mediatools"
)

var ErrInvalidVideo = errors.New("视频格式、内容或时长无效")
var ErrVideoToolsUnavailable = errors.New("当前环境缺少团队视频检测或解码工具")

var canvasImportVideoSlots = make(chan struct{}, 2)

type VideoFacts struct {
	Width          int
	Height         int
	DurationMicros int64
	HasAudio       bool
}

type canvasImportVideoOutput struct{ bytes.Buffer }

func (b *canvasImportVideoOutput) Write(data []byte) (int, error) {
	if len(data) > (1<<20)-b.Len() {
		return 0, errors.New("媒体工具输出过大")
	}
	return b.Buffer.Write(data)
}

func canvasImportVideoInputArgs(format string) []string {
	args := []string{"-protocol_whitelist", "pipe,cache", "-format_whitelist", format, "-f", format}
	if format == "mov" {
		args = append(args, "-enable_drefs", "0", "-use_absolute_path", "0")
	}
	return append(args, "-i", "cache:pipe:0")
}

// InspectVideo validates bounded bytes with restricted media processes. Process
// limits and protocol restrictions are not an OS filesystem sandbox.
func InspectVideo(parent context.Context, data []byte, mime string, maxBytes int, maxDurationMs int64) (VideoFacts, error) {
	invalid := func() (VideoFacts, error) {
		return VideoFacts{}, ErrInvalidVideo
	}
	if maxBytes <= 0 || maxDurationMs <= 0 || maxDurationMs > 3600*1000 || len(data) == 0 || len(data) > maxBytes || !VideoContainerComplete(data, mime) {
		return invalid()
	}
	format := ""
	switch mime {
	case "video/mp4":
		format = "mov"
	case "video/webm":
		format = "matroska"
	default:
		return invalid()
	}
	ctx, cancel := context.WithTimeout(parent, 90*time.Second)
	defer cancel()
	select {
	case canvasImportVideoSlots <- struct{}{}:
		defer func() { <-canvasImportVideoSlots }()
	case <-ctx.Done():
		return invalid()
	}
	dir, err := os.MkdirTemp("", "team-canvas-video-*")
	if err != nil {
		return invalid()
	}
	defer os.RemoveAll(dir)
	probe, err := mediatools.ResolveFFprobe()
	if err != nil {
		return VideoFacts{}, ErrVideoToolsUnavailable
	}
	decoder, err := mediatools.ResolveFFmpeg()
	if err != nil {
		return VideoFacts{}, ErrVideoToolsUnavailable
	}
	probeArgs := append([]string{"-v", "error"}, canvasImportVideoInputArgs(format)...)
	probeArgs = append(probeArgs, "-show_entries", "format=duration:stream=codec_type,codec_name,width,height", "-of", "json")
	var probeOut canvasImportVideoOutput
	if err := runCanvasImportVideoTool(ctx, probe, probeArgs, bytes.NewReader(data), &probeOut, dir); err != nil || ctx.Err() != nil {
		return invalid()
	}
	var info struct {
		Streams []struct {
			Type   string `json:"codec_type"`
			Codec  string `json:"codec_name"`
			Width  int    `json:"width"`
			Height int    `json:"height"`
		} `json:"streams"`
		Format struct {
			Duration string `json:"duration"`
		} `json:"format"`
	}
	if json.Unmarshal(probeOut.Bytes(), &info) != nil || len(info.Streams) == 0 || len(info.Streams) > 2 {
		return invalid()
	}
	width, height, videoCount, audioCount := 0, 0, 0, 0
	for _, stream := range info.Streams {
		switch stream.Type {
		case "video":
			videoCount++
			validCodec := (format == "mov" && (stream.Codec == "h264" || stream.Codec == "hevc" || stream.Codec == "mpeg4" || stream.Codec == "av1")) || (format == "matroska" && (stream.Codec == "vp8" || stream.Codec == "vp9" || stream.Codec == "av1"))
			if !validCodec || stream.Width < 1 || stream.Height < 1 || stream.Width > 8192 || stream.Height > 8192 || int64(stream.Width)*int64(stream.Height) > 16<<20 {
				return invalid()
			}
			width, height = stream.Width, stream.Height
		case "audio":
			audioCount++
			validCodec := (format == "mov" && (stream.Codec == "aac" || stream.Codec == "mp3" || stream.Codec == "opus")) || (format == "matroska" && (stream.Codec == "opus" || stream.Codec == "vorbis"))
			if !validCodec {
				return invalid()
			}
		default:
			return invalid()
		}
	}
	if videoCount != 1 || audioCount > 1 {
		return invalid()
	}
	declared, err := strconv.ParseFloat(info.Format.Duration, 64)
	if err != nil || math.IsNaN(declared) || math.IsInf(declared, 0) || declared <= 0 || declared > float64(maxDurationMs)/1000+1 {
		return invalid()
	}
	decodeArgs := []string{"-nostdin", "-v", "error", "-xerror", "-err_detect", "explode", "-max_alloc", "67108864", "-threads", "1", "-filter_threads", "1"}
	decodeArgs = append(decodeArgs, canvasImportVideoInputArgs(format)...)
	decodeArgs = append(decodeArgs, "-map", "0:v:0", "-map", "0:a?", "-sn", "-dn", "-progress", "pipe:1", "-f", "null", "-")
	var decodeOut canvasImportVideoOutput
	if err := runCanvasImportVideoTool(ctx, decoder, decodeArgs, bytes.NewReader(data), &decodeOut, dir); err != nil || ctx.Err() != nil {
		return invalid()
	}
	var frames, micros int64
	var ended bool
	for _, line := range strings.Split(decodeOut.String(), "\n") {
		key, value, found := strings.Cut(strings.TrimSpace(line), "=")
		if !found {
			continue
		}
		switch key {
		case "frame":
			frames, _ = strconv.ParseInt(strings.TrimSpace(value), 10, 64)
		case "out_time_us":
			micros, _ = strconv.ParseInt(strings.TrimSpace(value), 10, 64)
		case "progress":
			ended = value == "end"
		}
	}
	if !ended || frames < 1 || micros < 1 || micros > maxDurationMs*1000 {
		return invalid()
	}
	duration := (micros + 500) / 1000
	if math.Abs(declared*1000-float64(duration)) > 1000 {
		return invalid()
	}
	return VideoFacts{Width: width, Height: height, DurationMicros: micros, HasAudio: audioCount == 1}, nil
}
