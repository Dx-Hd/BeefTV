package model

import "testing"

func TestTeamGenerationChargeFingerprintCharacterProofCompatibility(t *testing.T) {
	base := TeamGenerationCharge{
		ID: "charge", TeamID: "team", MemberID: "member", TaskID: "task", OperationID: "op", CanvasID: "canvas", NodeID: "node",
		RequestHash: "request", Kind: "video", ModelKey: "fixture::video", Resolution: "720p", AspectRatio: "16:9",
		MediaReferenceSnapshot: "fixture-refs", RouteRun: 1, GenerateAudio: true, DurationMs: 5000,
		Points: 7, APICostMicros: 123, RateRevision: 2, ConfigRevision: 3, CanvasRevision: 4,
	}
	const skill = "fixture-skill-proof"
	const character = "fixture-character-proof"
	for _, tc := range []struct {
		name             string
		skill, character string
		want             string
	}{
		{"legacy", "", "", "fbcae28c2b1ac3674217e027c4a7158a9c662f2c1a29572bb857af5aa2d3521c"},
		{"legacy with skill", skill, "", "17c8840bcfc55399d4db8f50b2fa19e9a39a4b50f17d0295f9a6b7eb185514e1"},
		{"character only", "", character, "edde927c44107600027ebd2990895f26c1b455d0234087de9ae4c2980ba58c34"},
		{"character and skill", skill, character, "673c9825a2f0917dc138c49084c58b585067feeb1d3d98faa92f3a64235d7f36"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			charge := base
			charge.MediaSkillProofHash = tc.skill
			charge.MediaCharacterProofHash = tc.character
			if got := TeamGenerationChargeFingerprint(charge); got != tc.want {
				t.Fatalf("fingerprint = %s, want %s", got, tc.want)
			}
			if tc.character != "" {
				charge.MediaCharacterProofHash = "different-character-proof"
				if got := TeamGenerationChargeFingerprint(charge); got == tc.want {
					t.Fatal("changing character proof did not change the fingerprint")
				}
			}
		})
	}
}
