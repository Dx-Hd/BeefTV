package generation

import (
	"crypto/sha256"
	"encoding/json"
	"errors"
	"fmt"
	"math"
	"strings"

	"infinite-canvas/backend/internal/beeftv"
	"infinite-canvas/backend/internal/model"
)

// TeamVideoFramePlan binds every emitted reference, including repeated roles
// assigned to the same image, to the operation that will be submitted.
type TeamVideoFramePlan struct {
	Operation       string               `json:"operation"`
	FrameRoles      string               `json:"frameRoles"`
	MiddleFrameTime *float64             `json:"middleFrameTime,omitempty"`
	References      []TeamVideoFrameItem `json:"references"`
}

type TeamVideoFrameItem struct {
	NodeID     string `json:"nodeId"`
	Kind       string `json:"kind"`
	StorageKey string `json:"storageKey"`
	Role       string `json:"role"`
}

func teamVideoFrameSources(input Input) ([]model.TeamVideoFirstFrameReference, error) {
	var references []model.TeamVideoFirstFrameReference
	for _, group := range []struct {
		kind  string
		items []Media
	}{{"image", input.ReferenceImages}, {"video", input.ReferenceVideos}, {"audio", input.ReferenceAudios}} {
		for _, item := range group.items {
			if item.URL != "" || item.DataURL != "" {
				return nil, errors.New("invalid team video source")
			}
			references = append(references, model.TeamVideoFirstFrameReference{NodeID: item.ID, Kind: group.kind, StorageKey: item.StorageKey})
		}
	}
	return model.TeamVideoOrderedReferences(references)
}

func TeamVideoFrameInputPlan(input Input) (TeamVideoFramePlan, error) {
	invalid := errors.New("invalid team video frame plan")
	if input.Mode != "video" || input.Mask != nil {
		return TeamVideoFramePlan{}, invalid
	}
	for _, key := range []string{"videoH3Options", "videoOperation", "providerOptions"} {
		if input.Metadata[key] != nil {
			return TeamVideoFramePlan{}, invalid
		}
	}
	operation, ok := input.Metadata["videoEditOperation"].(string)
	if !ok || (operation != "image_to_video" && operation != "reference_to_video") {
		return TeamVideoFramePlan{}, invalid
	}
	refs, err := teamVideoFrameSources(input)
	if err != nil {
		return TeamVideoFramePlan{}, invalid
	}
	legacy := make([]beeftv.LegacyVideoReference, len(refs))
	byID := make(map[string]model.TeamVideoFirstFrameReference, len(refs))
	for index, ref := range refs {
		legacy[index] = beeftv.LegacyVideoReference{ID: ref.NodeID, Kind: ref.Kind}
		byID[ref.NodeID] = ref
	}
	roles := make([]string, 0, 3)
	for _, item := range []struct{ key, role string }{{"videoStartFrameNodeId", "first"}, {"videoEndFrameNodeId", "last"}, {"videoMiddleFrameNodeId", "middle"}} {
		value, exists := input.Metadata[item.key]
		if !exists || value == nil || value == "" {
			continue
		}
		id, ok := value.(string)
		if !ok || byID[id].Kind != "image" {
			return TeamVideoFramePlan{}, invalid
		}
		roles = append(roles, item.role)
	}
	if len(refs) == 0 || (len(roles) == 0 && operation != "reference_to_video") {
		return TeamVideoFramePlan{}, invalid
	}
	var middleTime *float64
	if raw, exists := input.Metadata["videoMiddleFrameTime"]; exists && raw != nil {
		value, ok := raw.(float64)
		if !ok || math.IsNaN(value) || math.IsInf(value, 0) || value <= 0 || !strings.Contains(strings.Join(roles, ","), "middle") {
			return TeamVideoFramePlan{}, invalid
		}
		middleTime = &value
	}
	if strings.Contains(strings.Join(roles, ","), "middle") && middleTime == nil {
		return TeamVideoFramePlan{}, invalid
	}
	if raw, exists := input.Metadata["videoReferenceOrder"]; exists && raw != nil {
		var order []string
		switch values := raw.(type) {
		case []string:
			order = values
		case []any:
			for _, value := range values {
				id, ok := value.(string)
				if !ok {
					return TeamVideoFramePlan{}, invalid
				}
				order = append(order, id)
			}
		default:
			return TeamVideoFramePlan{}, invalid
		}
		seen := make(map[string]bool, len(order))
		for _, id := range order {
			if id == "" || seen[id] || byID[id].NodeID == "" {
				return TeamVideoFramePlan{}, invalid
			}
			seen[id] = true
		}
	}
	selected, err := beeftv.VideoIntentReferences(beeftv.LegacyVideoInput{References: legacy, Metadata: input.Metadata})
	if err != nil {
		return TeamVideoFramePlan{}, invalid
	}
	plan := TeamVideoFramePlan{Operation: operation, FrameRoles: strings.Join(roles, ","), MiddleFrameTime: middleTime}
	counts := map[string]int{}
	for _, ref := range selected {
		source := refs[ref.SourceIndex]
		role := ref.Role
		if role == "reference_"+source.Kind {
			role = "reference"
		}
		counts[source.Kind]++
		if counts[source.Kind] > 16 {
			return TeamVideoFramePlan{}, invalid
		}
		plan.References = append(plan.References, TeamVideoFrameItem{NodeID: source.NodeID, Kind: source.Kind, StorageKey: source.StorageKey, Role: role})
	}
	return plan, nil
}

func (p TeamVideoFramePlan) Snapshot() (string, error) {
	raw, err := json.Marshal(p)
	if err != nil {
		return "", err
	}
	digest := sha256.Sum256(raw)
	return fmt.Sprintf("video-frames-v2:%x", digest), nil
}
