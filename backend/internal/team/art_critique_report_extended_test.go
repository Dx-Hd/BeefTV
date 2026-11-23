package team

import (
	"encoding/json"
	"errors"
	"testing"

	"infinite-canvas/backend/internal/artcritique"
)

func artCritiqueExtendedFixture(t *testing.T, count int) (artcritique.Run, []artcritique.Stage, map[string]any) {
	t.Helper()
	scene := map[string]any{"imageType": "landscape", "style": []string{}, "subjects": []any{}, "intendedFocus": "风景", "compositionType": []string{}, "lightingType": []string{}, "mood": "平静", "estimatedIntent": "空间感", "sceneDepth": "medium"}
	candidate := map[string]any{"id": "c1", "checkId": "visual-balance", "kind": "issue", "category": "composition", "title": "画面失衡", "observation": "左侧重量明显", "reason": "影响视觉平衡", "evidence": []string{"左侧占据画面"}, "severity": 0.8, "confidence": 0.9, "targetDescription": "左侧"}
	suggestion := map[string]any{"goal": "改善平衡", "actions": []string{"调整左侧"}, "preserve": []string{"保留主体"}, "expectedEffect": "视觉更平衡"}
	issue := map[string]any{"id": "i1", "category": "composition", "title": "画面失衡", "explanation": "左侧过重", "severity": "high", "confidence": 0.9, "targetDescription": "左侧", "suggestion": suggestion, "sourceCandidateIds": []string{"c1"}}
	target := map[string]any{"type": "box", "points": []any{map[string]any{"x": 0.1, "y": 0.1}, map[string]any{"x": 0.4, "y": 0.6}}}
	issues := []any{}
	if count == 9 {
		issues = append(issues, issue)
	}
	payloads := map[string]any{
		"analyze_art_scene":          map[string]any{"scene": scene},
		"review_art_composition":     map[string]any{"candidates": []any{candidate}},
		"review_art_color":           map[string]any{"candidates": []any{}},
		"review_art_lighting":        map[string]any{"candidates": []any{}},
		"review_art_structure":       map[string]any{"candidates": []any{}},
		"aggregate_art_critique":     map[string]any{"summary": "需要调整", "strengths": []string{"主体清楚"}, "issues": issues, "options": []any{}},
		"ground_art_critique_issues": map[string]any{"targets": []any{map[string]any{"issueId": "i1", "target": target, "groundingConfidence": 0.9}}},
		"verify_art_critique":        map[string]any{"decisions": []any{map[string]any{"issueId": "i1", "verdict": "confirmed", "confidence": 0.9, "reason": "证据清楚"}}},
		"generate_art_edit_prompts":  map[string]any{"prompts": []any{map[string]any{"issueId": "i1", "editPrompt": "只调整左侧布局并保留主体。"}}},
	}
	stages := make([]artcritique.Stage, 0, count)
	for _, name := range artCritiqueStageOrder[:count] {
		payload, err := json.Marshal(payloads[name])
		if err != nil {
			t.Fatal(err)
		}
		response, err := json.Marshal(artCritiqueToolResponse{Content: string(payload), ToolCalls: []artCritiqueToolCall{}})
		if err != nil {
			t.Fatal(err)
		}
		stages = append(stages, artcritique.Stage{Name: name, State: "received", ResponseJSON: string(response), ResponseSHA256: artCritiqueDigest(response)})
	}
	reportIssues := []any{}
	if count == 9 {
		result := map[string]any{}
		for key, value := range issue {
			result[key] = value
		}
		result["target"], result["targetSource"], result["groundingConfidence"] = target, "model", 0.9
		result["verification"] = map[string]any{"verdict": "confirmed", "confidence": 0.9, "reason": "证据清楚"}
		result["editPrompt"] = "只调整左侧布局并保留主体。"
		reportIssues = append(reportIssues, result)
	}
	report := map[string]any{"schemaVersion": 1, "rubricVersion": "2026-08-v1", "summary": "需要调整", "strengths": []string{"主体清楚"}, "issues": reportIssues, "sourceFingerprint": "fixture", "createdAt": "2026-01-01T00:00:00Z", "scene": scene}
	if count == 9 {
		report["verificationSummary"] = map[string]int{"checked": 1, "confirmed": 1, "uncertain": 0, "rejected": 0}
	}
	state := map[string]any{"schemaVersion": 1, "status": "completed", "sourceNodeId": "source", "sourceFingerprint": "fixture", "lastRunId": "run", "lastRunModel": "fixture::vision", "analysisStage": "completed", "updatedAt": "2026-01-01T00:00:00Z", "report": report}
	return artcritique.Run{ModelKey: "fixture::vision"}, stages, state
}

func TestArtCritiqueCandidateFilteringAndStableIDs(t *testing.T) {
	candidate := func(id, check, category string, confidence float64) map[string]any {
		return map[string]any{"id": id, "checkId": check, "kind": "issue", "category": category, "title": "有效标题", "observation": "实际观察", "reason": "影响表达", "evidence": []any{"可见证据"}, "severity": 0.8, "confidence": confidence, "targetDescription": "左侧"}
	}
	encode := func(items ...any) json.RawMessage {
		data, _ := json.Marshal(map[string]any{"candidates": items})
		return data
	}
	payloads := map[string]json.RawMessage{
		"review_art_composition": encode(candidate("drop", "visual-balance", "composition", 0.4), candidate("dup", "visual-balance", "composition", 0.9), candidate("dup", "subject-placement", "composition", 0.8)),
		"review_art_color":       encode(candidate("dup", "palette", "color", 0.85)),
		"review_art_lighting":    encode(candidate("bad", "unknown", "lighting", 0.9)),
		"review_art_structure":   encode(candidate("portrait", "human-proportion", "proportion", 0.9)),
	}
	ordered, byID, err := artCritiqueCandidatesOrdered(payloads, "landscape")
	if err != nil || len(ordered) != 3 || len(byID) != 3 || ordered[0].ID != "dup" || ordered[1].ID != "dup-2" || ordered[2].ID != "dup-3" || ordered[2].Reviewer != "color" {
		t.Fatalf("candidate filtering: %+v %v", ordered, err)
	}
	payloads["review_art_color"] = json.RawMessage(`{"candidates":[{"category":"color","severity":null}]}`)
	if _, _, err := artCritiqueCandidatesOrdered(payloads, "landscape"); !errors.Is(err, ErrGenerationReview) {
		t.Fatalf("malformed candidate accepted: %v", err)
	}
}

func TestArtCritiqueExtendedReportBindsRealStageResults(t *testing.T) {
	for _, count := range []int{6, 9} {
		t.Run(string(rune('0'+count))+" stages", func(t *testing.T) {
			run, stages, state := artCritiqueExtendedFixture(t, count)
			encoded, _ := json.Marshal(state)
			if err := verifyArtCritiqueReport(run, stages, encoded); err != nil {
				t.Fatalf("valid report rejected: %v", err)
			}
			var changed map[string]any
			if err := json.Unmarshal(encoded, &changed); err != nil {
				t.Fatal(err)
			}
			changed["report"].(map[string]any)["summary"] = "伪造总结"
			forged, _ := json.Marshal(changed)
			if err := verifyArtCritiqueReport(run, stages, forged); !errors.Is(err, ErrGenerationReview) {
				t.Fatalf("forged summary accepted: %v", err)
			}
			if count == 9 {
				for _, field := range []string{"title", "target", "verification", "editPrompt", "sourceCandidateIds"} {
					if err := json.Unmarshal(encoded, &changed); err != nil {
						t.Fatal(err)
					}
					issue := changed["report"].(map[string]any)["issues"].([]any)[0].(map[string]any)
					switch field {
					case "target":
						issue[field] = map[string]any{"type": "global", "points": []any{}}
					case "verification":
						issue[field] = map[string]any{"verdict": "confirmed", "confidence": 1, "reason": "伪造"}
					case "sourceCandidateIds":
						issue[field] = []string{"other"}
					default:
						issue[field] = "伪造"
					}
					forged, _ = json.Marshal(changed)
					if err := verifyArtCritiqueReport(run, stages, forged); !errors.Is(err, ErrGenerationReview) {
						t.Fatalf("forged %s accepted: %v", field, err)
					}
				}
			}
		})
	}
}
