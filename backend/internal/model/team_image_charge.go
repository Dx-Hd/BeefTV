package model

import (
	"crypto/sha256"
	"encoding/json"
	"fmt"
)

// TeamGenerationChargeFingerprint binds a frozen wire request to the admitted price.
// Status and timestamps are excluded because settlement changes them later.
func TeamGenerationChargeFingerprint(c TeamGenerationCharge) string {
	value := struct {
		ID, TeamID, MemberID, TaskID, OperationID, CanvasID, NodeID   string
		RequestHash, Kind, ModelKey, Resolution, Quality, AspectRatio string
		ImageReferences, MediaReferences                              string
		AudioVoice, AudioFormat, AudioSpeed, AudioPitch, AudioVolume  string
		RouteRun                                                      int
		HasMask, Transparent, GenerateAudio                           bool
		TextCharacters, PointsPerThousand, APICostMicrosPerThousand   int64
		DurationMs, PointsPerSecond, APICostMicrosPerSec              int64
		Points, APICost, RateRevision, ConfigRevision, CanvasRevision int64
	}{
		c.ID, c.TeamID, c.MemberID, c.TaskID, c.OperationID, c.CanvasID, c.NodeID,
		c.RequestHash, c.Kind, c.ModelKey, c.Resolution, c.Quality, c.AspectRatio,
		c.ImageReferenceSnapshot, c.MediaReferenceSnapshot,
		c.AudioVoice, c.AudioFormat, c.AudioSpeed, c.AudioPitch, c.AudioVolume,
		c.RouteRun, c.HasMask, c.TransparentBackground, c.GenerateAudio,
		c.TextCharacters, c.PointsPerThousand, c.APICostMicrosPerThousand,
		c.DurationMs, c.PointsPerSecond, c.APICostMicrosPerSec,
		c.Points, c.APICostMicros, c.RateRevision, c.ConfigRevision, c.CanvasRevision,
	}
	raw, _ := json.Marshal(value)
	digest := sha256.Sum256(raw)
	if c.MediaSkillProofHash != "" {
		bound, _ := json.Marshal(struct {
			Charge string
			Skill  string
		}{fmt.Sprintf("%x", digest), c.MediaSkillProofHash})
		digest = sha256.Sum256(bound)
	}
	if c.MediaCharacterProofHash != "" {
		bound, _ := json.Marshal(struct {
			Charge    string
			Character string
		}{fmt.Sprintf("%x", digest), c.MediaCharacterProofHash})
		digest = sha256.Sum256(bound)
	}
	return fmt.Sprintf("%x", digest)
}
