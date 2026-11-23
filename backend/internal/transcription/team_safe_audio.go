package transcription

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/binary"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"os"
	"strings"
	"time"

	"infinite-canvas/backend/internal/mediatools"
)

const (
	TeamCloudMaxSourceBytes = 256 << 20
	TeamCloudMaxPCMBytes    = 24 << 20
	TeamCloudSampleRate     = 16000
)

var ErrTeamCloudSandboxUnavailable = errors.New("当前平台没有可用的受限音视频解码环境")

type TeamCloudAudio struct {
	SourceSHA256 string
	AudioSHA256  string
	Samples      int64
	WAV          []byte
}

type teamCloudLimitedBuffer struct {
	bytes.Buffer
}

func (b *teamCloudLimitedBuffer) Write(data []byte) (int, error) {
	if len(data) > TeamCloudMaxPCMBytes-b.Len() {
		return 0, errors.New("音频超过云端转写安全时长上限")
	}
	return b.Buffer.Write(data)
}

func teamCloudDemuxer(mime string) string {
	switch strings.ToLower(strings.TrimSpace(strings.Split(mime, ";")[0])) {
	case "audio/wav", "audio/x-wav", "audio/wave", "audio/vnd.wave":
		return "wav"
	case "audio/mpeg", "audio/mp3", "audio/x-mpeg":
		return "mp3"
	case "audio/mp4", "audio/x-m4a", "audio/m4a", "video/mp4", "video/quicktime", "video/3gpp", "audio/3gpp":
		return "mov"
	case "audio/webm", "video/webm", "video/x-matroska":
		return "matroska"
	case "audio/ogg", "audio/opus", "video/ogg":
		return "ogg"
	case "audio/flac", "audio/x-flac":
		return "flac"
	case "audio/aac", "audio/aacp":
		return "aac"
	case "audio/aiff", "audio/x-aiff":
		return "aiff"
	case "video/x-msvideo":
		return "avi"
	case "video/mpeg":
		return "mpeg"
	case "video/mp2t":
		return "mpegts"
	default:
		return ""
	}
}

func teamCloudDecoderArgs(format string) []string {
	args := []string{"-nostdin", "-v", "error", "-xerror", "-err_detect", "explode", "-max_alloc", "67108864", "-threads", "1", "-filter_threads", "1", "-protocol_whitelist", "pipe,cache", "-format_whitelist", format, "-f", format}
	if format == "mov" {
		args = append(args, "-enable_drefs", "0", "-use_absolute_path", "0")
	}
	return append(args, "-i", "cache:pipe:0", "-map", "0:a:0", "-vn", "-sn", "-dn", "-ac", "1", "-ar", "16000", "-c:a", "pcm_s16le", "-f", "s16le", "pipe:1")
}

func DecodeTeamCloudAudio(ctx context.Context, reader io.Reader, mime string, expectedSize int64) (TeamCloudAudio, error) {
	var result TeamCloudAudio
	format := teamCloudDemuxer(mime)
	if format == "" {
		return result, errors.New("该音视频格式暂不支持安全云端转写")
	}
	if reader == nil || expectedSize <= 0 || expectedSize > TeamCloudMaxSourceBytes {
		return result, errors.New("素材不可用或超过云端转写安全大小上限")
	}
	if err := ctx.Err(); err != nil {
		return result, err
	}
	dir, err := os.MkdirTemp("", "team-transcription-decode-*")
	if err != nil {
		return result, errors.New("无法准备云端转写素材")
	}
	defer os.RemoveAll(dir)
	source, err := os.CreateTemp(dir, "source-*")
	if err != nil {
		return result, errors.New("无法准备云端转写素材")
	}
	defer source.Close()
	digest := sha256.New()
	written, err := io.Copy(io.MultiWriter(source, digest), io.LimitReader(reader, expectedSize+1))
	if err != nil || written != expectedSize {
		return result, errors.New("素材内容已变化，请重新报价")
	}
	if _, err := source.Seek(0, io.SeekStart); err != nil {
		return result, errors.New("无法准备云端转写素材")
	}
	var pcm []byte
	if format == "wav" && written <= TeamCloudMaxPCMBytes+44 {
		data, readErr := io.ReadAll(source)
		if readErr == nil {
			pcm, _ = teamCloudPCM(data)
			if pcm != nil {
				verified := sha256.Sum256(data)
				if !bytes.Equal(verified[:], digest.Sum(nil)) {
					return result, errors.New("素材内容已变化，请重新报价")
				}
			}
		}
		if _, err := source.Seek(0, io.SeekStart); err != nil {
			return result, errors.New("无法准备云端转写素材")
		}
	}
	if pcm == nil {
		binary, err := mediatools.ResolveFFmpeg()
		if err != nil {
			return result, errors.New("云端转写需要可用的 ffmpeg 才能安全解码该素材")
		}
		args := teamCloudDecoderArgs(format)
		limited, cancel := context.WithTimeout(ctx, 90*time.Second)
		var output teamCloudLimitedBuffer
		verified := sha256.New()
		err = runTeamCloudDecoder(limited, binary, args, io.TeeReader(source, verified), &output, dir)
		contextErr := limited.Err()
		cancel()
		if errors.Is(err, ErrTeamCloudSandboxUnavailable) {
			return result, err
		}
		if err != nil || contextErr != nil {
			return result, errors.New("无法在安全限制内完整解码音频，请检查素材和 ffmpeg")
		}
		if !bytes.Equal(verified.Sum(nil), digest.Sum(nil)) {
			return result, errors.New("素材内容已变化，请重新报价")
		}
		pcm = output.Bytes()
	}
	if err := ctx.Err(); err != nil {
		return result, err
	}
	if len(pcm) == 0 || len(pcm)%2 != 0 || len(pcm) > TeamCloudMaxPCMBytes {
		return result, errors.New("素材没有可用音频或超过云端转写安全时长上限")
	}
	audioHash := sha256.Sum256(pcm)
	result.SourceSHA256 = hex.EncodeToString(digest.Sum(nil))
	result.AudioSHA256 = hex.EncodeToString(audioHash[:])
	result.Samples = int64(len(pcm) / 2)
	result.WAV = teamCloudPCMToWAV(pcm)
	return result, nil
}

func teamCloudPCMToWAV(pcm []byte) []byte {
	wav := make([]byte, 44+len(pcm))
	copy(wav[0:4], "RIFF")
	binary.LittleEndian.PutUint32(wav[4:8], uint32(len(wav)-8))
	copy(wav[8:16], "WAVEfmt ")
	binary.LittleEndian.PutUint32(wav[16:20], 16)
	binary.LittleEndian.PutUint16(wav[20:22], 1)
	binary.LittleEndian.PutUint16(wav[22:24], 1)
	binary.LittleEndian.PutUint32(wav[24:28], TeamCloudSampleRate)
	binary.LittleEndian.PutUint32(wav[28:32], TeamCloudSampleRate*2)
	binary.LittleEndian.PutUint16(wav[32:34], 2)
	binary.LittleEndian.PutUint16(wav[34:36], 16)
	copy(wav[36:40], "data")
	binary.LittleEndian.PutUint32(wav[40:44], uint32(len(pcm)))
	copy(wav[44:], pcm)
	return wav
}

func teamCloudPCM(wav []byte) ([]byte, error) {
	invalid := errors.New("云端转写需要完整的 16 kHz 单声道 16 位 PCM WAV")
	if len(wav) < 44 || len(wav) > TeamCloudMaxSourceBytes || string(wav[:4]) != "RIFF" || string(wav[8:12]) != "WAVE" || int64(binary.LittleEndian.Uint32(wav[4:8]))+8 != int64(len(wav)) {
		return nil, invalid
	}
	validFormat := false
	var pcm []byte
	offset, chunks := 12, 0
	for offset+8 <= len(wav) {
		chunks++
		if chunks > 256 {
			return nil, invalid
		}
		name := string(wav[offset : offset+4])
		size := int64(binary.LittleEndian.Uint32(wav[offset+4 : offset+8]))
		start := int64(offset + 8)
		end := start + size
		next := end + size%2
		if end < start || next > int64(len(wav)) {
			return nil, invalid
		}
		chunk := wav[int(start):int(end)]
		switch name {
		case "fmt ":
			if validFormat || len(chunk) != 16 || binary.LittleEndian.Uint16(chunk[:2]) != 1 || binary.LittleEndian.Uint16(chunk[2:4]) != 1 || binary.LittleEndian.Uint32(chunk[4:8]) != TeamCloudSampleRate || binary.LittleEndian.Uint32(chunk[8:12]) != TeamCloudSampleRate*2 || binary.LittleEndian.Uint16(chunk[12:14]) != 2 || binary.LittleEndian.Uint16(chunk[14:16]) != 16 {
				return nil, invalid
			}
			validFormat = true
		case "data":
			if pcm != nil {
				return nil, invalid
			}
			pcm = chunk
		}
		offset = int(next)
	}
	if offset != len(wav) || !validFormat || len(pcm) == 0 || len(pcm)%2 != 0 || len(pcm) > TeamCloudMaxPCMBytes {
		return nil, invalid
	}
	return pcm, nil
}

func PrepareTeamCloudWAV(ctx context.Context, reader io.Reader, mime string) (string, func(), error) {
	if mime != "audio/wav" || reader == nil {
		return "", nil, errors.New("云端音频格式无效")
	}
	wav, err := io.ReadAll(io.LimitReader(reader, TeamCloudMaxPCMBytes+45))
	if err != nil || len(wav) > TeamCloudMaxPCMBytes+44 {
		return "", nil, errors.New("云端音频超过安全上限")
	}
	if _, _, err := TeamCloudWAVFingerprint(wav); err != nil {
		return "", nil, err
	}
	if err := ctx.Err(); err != nil {
		return "", nil, err
	}
	file, err := os.CreateTemp("", "team-transcription-*.wav")
	if err != nil {
		return "", nil, errors.New("无法准备云端音频")
	}
	path := file.Name()
	cleanup := func() { _ = os.Remove(path) }
	written, writeErr := file.Write(wav)
	closeErr := file.Close()
	if writeErr != nil || written != len(wav) || closeErr != nil {
		cleanup()
		return "", nil, errors.New("无法准备云端音频")
	}
	return path, cleanup, nil
}

func TeamCloudWAVFingerprint(wav []byte) (string, int64, error) {
	pcm, err := teamCloudPCM(wav)
	if err != nil {
		return "", 0, err
	}
	digest := sha256.Sum256(pcm)
	return fmt.Sprintf("%x", digest), int64(len(pcm) / 2), nil
}
