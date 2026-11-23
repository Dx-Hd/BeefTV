package model

import (
	"crypto/sha256"
	"encoding/json"
	"errors"
	"fmt"
	"strings"
	"unicode"
)

type TeamVideoFirstFrameReference struct {
	NodeID     string `json:"nodeId"`
	Kind       string `json:"kind"`
	StorageKey string `json:"storageKey"`
}

// TeamVideoOrderedReferences validates source identities and mirrors the media
// task's image, video and audio grouping while retaining each group's order.
func TeamVideoOrderedReferences(references []TeamVideoFirstFrameReference) ([]TeamVideoFirstFrameReference, error) {
	invalid := errors.New("invalid team video references")
	validID := func(value string) bool {
		return value != "" && value == strings.TrimSpace(value) && len(value) <= 80 && strings.IndexFunc(value, unicode.IsControl) < 0
	}
	if len(references) == 0 || len(references) > 48 {
		return nil, invalid
	}
	groups := map[string][]TeamVideoFirstFrameReference{"image": {}, "video": {}, "audio": {}}
	seen := make(map[string]bool, len(references))
	for _, reference := range references {
		if !validID(reference.NodeID) || seen[reference.NodeID] || !strings.HasPrefix(reference.StorageKey, "resource:") || !validID(strings.TrimPrefix(reference.StorageKey, "resource:")) {
			return nil, invalid
		}
		if _, ok := groups[reference.Kind]; !ok || len(groups[reference.Kind]) >= 16 {
			return nil, invalid
		}
		seen[reference.NodeID] = true
		groups[reference.Kind] = append(groups[reference.Kind], reference)
	}
	ordered := append(append(groups["image"], groups["video"]...), groups["audio"]...)
	return ordered, nil
}

func TeamVideoFirstFrameSnapshot(firstFrame string, references []TeamVideoFirstFrameReference) (string, error) {
	invalid := errors.New("invalid team video first-frame references")
	ordered, err := TeamVideoOrderedReferences(references)
	if err != nil {
		return "", invalid
	}
	frameFound := false
	for _, reference := range ordered {
		if reference.NodeID == firstFrame && reference.Kind == "image" {
			frameFound = true
		}
	}
	if !frameFound {
		return "", invalid
	}
	raw, err := json.Marshal(struct {
		Operation  string                         `json:"operation"`
		FirstFrame string                         `json:"firstFrame"`
		References []TeamVideoFirstFrameReference `json:"references"`
	}{"image_to_video", firstFrame, ordered})
	if err != nil {
		return "", err
	}
	digest := sha256.Sum256(raw)
	return fmt.Sprintf("first-frame-v1:%x", digest), nil
}
