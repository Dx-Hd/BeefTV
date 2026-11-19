package transcription

import (
	"bytes"
	"context"
	"encoding/binary"
	"testing"
)

func TestTeamCloudAudioUsesActualPCMAndRejectsUnsafeInputs(t *testing.T) {
	t.Setenv("CANVAS_FFMPEG_PATH", "Z:/nonexistent/team-fixture-ffmpeg.exe")
	pcm := bytes.Repeat([]byte{1, 2}, 16001)
	wav := teamCloudPCMToWAV(pcm)
	result, err := DecodeTeamCloudAudio(context.Background(), bytes.NewReader(wav), "audio/wav", int64(len(wav)))
	if err != nil || result.Samples != 16001 || result.SourceSHA256 == "" || result.AudioSHA256 == "" {
		t.Fatalf("unexpected decoded audio: samples=%d err=%v", result.Samples, err)
	}
	digest, samples, err := TeamCloudWAVFingerprint(result.WAV)
	if err != nil || digest != result.AudioSHA256 || samples != result.Samples {
		t.Fatal("canonical WAV does not preserve PCM", err)
	}
	changed := append([]byte(nil), wav...)
	changed[len(changed)-1]++
	other, err := DecodeTeamCloudAudio(context.Background(), bytes.NewReader(changed), "audio/wav", int64(len(changed)))
	if err != nil || other.SourceSHA256 == result.SourceSHA256 || other.AudioSHA256 == result.AudioSHA256 {
		t.Fatal("content mutation was not detected", err)
	}
	for name, mutate := range map[string]func([]byte){
		"truncated":          func(b []byte) { binary.LittleEndian.PutUint32(b[4:8], uint32(len(b)-9)) },
		"compressed":         func(b []byte) { binary.LittleEndian.PutUint16(b[20:22], 3) },
		"stereo":             func(b []byte) { binary.LittleEndian.PutUint16(b[22:24], 2) },
		"sample rate":        func(b []byte) { binary.LittleEndian.PutUint32(b[24:28], 8000) },
		"forged data length": func(b []byte) { binary.LittleEndian.PutUint32(b[40:44], 2) },
	} {
		t.Run(name, func(t *testing.T) {
			bad := append([]byte(nil), wav...)
			mutate(bad)
			if _, err := DecodeTeamCloudAudio(context.Background(), bytes.NewReader(bad), "audio/wav", int64(len(bad))); err == nil {
				t.Fatal("invalid WAV accepted")
			}
		})
	}
	if _, err := DecodeTeamCloudAudio(context.Background(), bytes.NewReader(wav), "video/mp4", int64(len(wav))); err == nil {
		t.Fatal("unvalidated container accepted")
	}
	if _, err := DecodeTeamCloudAudio(context.Background(), bytes.NewReader(wav), "audio/wav", int64(len(wav)+1)); err == nil {
		t.Fatal("incorrect source size accepted")
	}
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	if _, err := DecodeTeamCloudAudio(ctx, bytes.NewReader(wav), "audio/wav", int64(len(wav))); err == nil {
		t.Fatal("cancelled operation accepted")
	}
}

func TestTeamCloudAudioDiscardsExtraChunks(t *testing.T) {
	t.Setenv("CANVAS_FFMPEG_PATH", "Z:/nonexistent/team-fixture-ffmpeg.exe")
	wav := teamCloudPCMToWAV([]byte{1, 2, 3, 4})
	wav = append(wav, []byte{'L', 'I', 'S', 'T', 4, 0, 0, 0, 't', 'e', 's', 't'}...)
	binary.LittleEndian.PutUint32(wav[4:8], uint32(len(wav)-8))
	result, err := DecodeTeamCloudAudio(context.Background(), bytes.NewReader(wav), "audio/wav", int64(len(wav)))
	if err != nil || len(result.WAV) != 48 || bytes.Contains(result.WAV, []byte("LIST")) {
		t.Fatalf("extra chunk survived canonicalization: %v", err)
	}
	for i := 0; i < 256; i++ {
		wav = append(wav, []byte{'J', 'U', 'N', 'K', 0, 0, 0, 0}...)
	}
	binary.LittleEndian.PutUint32(wav[4:8], uint32(len(wav)-8))
	if _, err := DecodeTeamCloudAudio(context.Background(), bytes.NewReader(wav), "audio/wav", int64(len(wav))); err == nil {
		t.Fatal("excessive chunk count accepted")
	}
}
