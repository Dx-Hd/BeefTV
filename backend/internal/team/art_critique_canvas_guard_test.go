package team

import (
	"encoding/json"
	"errors"
	"testing"
)

func TestArtCritiqueCanvasGuardProtectsResultsAcrossOrdinarySaves(t *testing.T) {
	legacy := json.RawMessage(`{"nodes":[{"id":"critique","type":"ai-art-critique","metadata":{"artCritique":{"schemaVersion":1,"status":"completed","lastRunId":"old-run","report":{"summary":"原报告","large":9007199254740993}}}},{"id":"image","type":"image","metadata":{}}]}`)
	cases := []struct {
		name    string
		current json.RawMessage
		nodes   json.RawMessage
		wantErr error
	}{
		{"new without result", nil, json.RawMessage(`[{"id":"n","type":"ai-art-critique","metadata":{}}]`), nil},
		{"new idle node", nil, json.RawMessage(`[{"id":"n","type":"ai-art-critique","metadata":{"artCritique":{"schemaVersion":1,"status":"idle"}}}]`), nil},
		{"new forged completed", nil, json.RawMessage(`[{"id":"n","type":"ai-art-critique","metadata":{"artCritique":{"schemaVersion":1,"status":"completed","report":{"summary":"伪造"}}}}]`), ErrGenerationReview},
		{"new forged running", nil, json.RawMessage(`[{"id":"n","type":"ai-art-critique","metadata":{"artCritique":{"schemaVersion":1,"status":"running"}}}]`), ErrGenerationReview},
		{"copy legacy into new canvas", nil, json.RawMessage(`[{"id":"critique","type":"ai-art-critique","metadata":{"artCritique":{"schemaVersion":1,"status":"completed","lastRunId":"old-run","report":{"summary":"原报告","large":9007199254740993}}}}]`), ErrGenerationReview},
		{"copy report to new node", legacy, json.RawMessage(`[{"id":"other","type":"ai-art-critique","metadata":{"artCritique":{"schemaVersion":1,"status":"completed","lastRunId":"old-run","report":{"summary":"原报告","large":9007199254740993}}}}]`), ErrGenerationReview},
		{"preserve legacy unchanged", legacy, json.RawMessage(`[{"type":"ai-art-critique","id":"critique","metadata":{"other":"changed","artCritique":{"report":{"large":9007199254740993,"summary":"原报告"},"lastRunId":"old-run","status":"completed","schemaVersion":1}}},{"id":"image","type":"image","metadata":{}}]`), nil},
		{"change report", legacy, json.RawMessage(`[{"id":"critique","type":"ai-art-critique","metadata":{"artCritique":{"schemaVersion":1,"status":"completed","lastRunId":"old-run","report":{"summary":"伪造","large":9007199254740993}}}}]`), ErrGenerationReview},
		{"change precise integer", legacy, json.RawMessage(`[{"id":"critique","type":"ai-art-critique","metadata":{"artCritique":{"schemaVersion":1,"status":"completed","lastRunId":"old-run","report":{"summary":"原报告","large":9007199254740992}}}}]`), ErrGenerationReview},
		{"change node type", legacy, json.RawMessage(`[{"id":"critique","type":"image","metadata":{"artCritique":{"schemaVersion":1,"status":"completed","lastRunId":"old-run","report":{"summary":"原报告","large":9007199254740993}}}}]`), ErrGenerationReview},
		{"duplicate protected node", legacy, json.RawMessage(`[{"id":"critique","type":"ai-art-critique","metadata":{"artCritique":{"schemaVersion":1,"status":"completed","lastRunId":"old-run","report":{"summary":"原报告","large":9007199254740993}}}},{"id":"critique","type":"ai-art-critique","metadata":{}}]`), ErrGenerationReview},
		{"delete node", legacy, json.RawMessage(`[{"id":"image","type":"image","metadata":{}}]`), nil},
		{"clear report", legacy, json.RawMessage(`[{"id":"critique","type":"ai-art-critique","metadata":{}}]`), nil},
		{"reset to idle", legacy, json.RawMessage(`[{"id":"critique","type":"ai-art-critique","metadata":{"artCritique":{"status":"idle","schemaVersion":1}}}]`), nil},
		{"cross team copy to new canvas", nil, json.RawMessage(`[{"id":"critique","type":"ai-art-critique","metadata":{"artCritique":{"schemaVersion":1,"status":"completed","lastRunId":"foreign-run","report":{"summary":"外部团队"}}}}]`), ErrGenerationReview},
		{"null nodes", legacy, json.RawMessage(`null`), ErrInvalid},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			err := ValidateArtCritiqueCanvasNodes(tc.current, tc.nodes)
			if !errors.Is(err, tc.wantErr) {
				t.Fatalf("got %v; want %v", err, tc.wantErr)
			}
		})
	}
}
