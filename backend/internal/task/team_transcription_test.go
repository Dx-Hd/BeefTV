package task

import (
	"bytes"
	"crypto/sha256"
	"fmt"
	"io"
	"strings"
	"testing"
)

func TestTeamTranscriptionMediaContentFence(t *testing.T) {
	original := []byte("synthetic audio")
	digest := sha256.Sum256(original)
	for _, tc := range []struct {
		name      string
		data      []byte
		wantError bool
	}{
		{"unchanged", original, false},
		{"same size changed", []byte("synthetic audiO"), true},
		{"truncated", original[:4], true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			reader := &teamTranscriptionReader{ReadCloser: io.NopCloser(bytes.NewReader(tc.data)), hash: sha256.New(), expected: fmt.Sprintf("%x", digest)}
			_, err := io.Copy(io.Discard, reader)
			if (err != nil) != tc.wantError {
				t.Fatalf("content fence returned %v", err)
			}
		})
	}
}

func TestTeamTranscriptionRequiresConfiguredLocalWhisper(t *testing.T) {
	for _, address := range []string{"http://127.0.0.1:1234", "http://localhost:1234", "http://[::1]:1234"} {
		if err := TeamWhisperConfigError(address); err != nil {
			t.Fatalf("local address rejected: %v", err)
		}
	}
	for _, address := range []string{"", "http://example.invalid", "http://192.168.1.1", "http://127.0.0.1:1234/?key=fixture", "file:///tmp/fixture"} {
		if err := TeamWhisperConfigError(address); err == nil {
			t.Fatalf("invalid address accepted: %q", address)
		}
	}
	if err := TeamWhisperConfigError(""); err == nil || !strings.Contains(err.Error(), "未配置") {
		t.Fatalf("missing configuration not explained: %v", err)
	}
}
