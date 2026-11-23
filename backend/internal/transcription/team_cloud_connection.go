package transcription

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"net/url"
	"strings"

	"infinite-canvas/backend/internal/beeftv"
)

func TeamCloudConnectionFingerprint(credential beeftv.Credential) (string, string, error) {
	base := strings.TrimRight(strings.TrimSpace(credential.BaseURL), "/")
	parsed, err := url.Parse(base)
	if err != nil || (parsed.Scheme != "http" && parsed.Scheme != "https") || parsed.Hostname() == "" || parsed.User != nil || parsed.RawQuery != "" || parsed.Fragment != "" || strings.TrimSpace(credential.APIKey) == "" || strings.TrimSpace(credential.TokenID) == "" || strings.TrimSpace(credential.AccountID) == "" {
		return "", "", errors.New("云端转写连接不可用，请由工作区所有者检查")
	}
	target := strings.TrimSuffix(base, "/v1") + "/v1/audio/transcriptions"
	encoded, err := json.Marshal([]string{base, credential.AccountID, credential.TokenID, credential.APIKey})
	if err != nil {
		return "", "", err
	}
	connectionHash := sha256.Sum256(encoded)
	targetHash := sha256.Sum256([]byte(target))
	return hex.EncodeToString(connectionHash[:]), hex.EncodeToString(targetHash[:]), nil
}
