package team

import (
	"encoding/json"
	"reflect"
	"time"

	"infinite-canvas/backend/internal/artcritique"
)

func artCritiqueJSONFields(raw []byte, names ...string) (map[string]json.RawMessage, bool) {
	var fields map[string]json.RawMessage
	if json.Unmarshal(raw, &fields) != nil || len(fields) != len(names) {
		return nil, false
	}
	for _, name := range names {
		if _, ok := fields[name]; !ok {
			return nil, false
		}
	}
	return fields, true
}

func artCritiqueResponsePayload(stage artcritique.Stage) ([]byte, error) {
	var response artCritiqueToolResponse
	if json.Unmarshal([]byte(stage.ResponseJSON), &response) != nil || !validArtCritiqueToolResponse(response, stage.Name) {
		return nil, ErrGenerationReview
	}
	if len(response.ToolCalls) == 1 {
		return []byte(response.ToolCalls[0].Function.Arguments), nil
	}
	return []byte(response.Content), nil
}

func verifyArtCritiqueReport(run artcritique.Run, stages []artcritique.Stage, state []byte) error {
	if len(stages) == 6 || len(stages) == 9 {
		return verifyExtendedArtCritiqueReport(run, stages, state)
	}
	if len(stages) != 5 {
		return ErrGenerationReview
	}
	stateFields, ok := artCritiqueJSONFields(state, "schemaVersion", "status", "sourceNodeId", "sourceFingerprint", "lastRunId", "lastRunModel", "analysisStage", "report", "updatedAt")
	if !ok {
		return ErrGenerationReview
	}
	var saved struct {
		LastRunModel  string `json:"lastRunModel"`
		AnalysisStage string `json:"analysisStage"`
		UpdatedAt     string `json:"updatedAt"`
	}
	if json.Unmarshal(state, &saved) != nil || saved.LastRunModel != run.ModelKey || saved.AnalysisStage != "completed" {
		return ErrGenerationReview
	}
	if _, err := time.Parse(time.RFC3339Nano, saved.UpdatedAt); err != nil {
		return ErrGenerationReview
	}
	reportFields, ok := artCritiqueJSONFields(stateFields["report"], "schemaVersion", "rubricVersion", "summary", "strengths", "issues", "sourceFingerprint", "createdAt", "scene")
	if !ok {
		return ErrGenerationReview
	}
	var report struct {
		RubricVersion string            `json:"rubricVersion"`
		Summary       string            `json:"summary"`
		Strengths     []json.RawMessage `json:"strengths"`
		Issues        []json.RawMessage `json:"issues"`
		CreatedAt     string            `json:"createdAt"`
	}
	if json.Unmarshal(stateFields["report"], &report) != nil || report.RubricVersion != "2026-08-v1" || report.Strengths == nil || len(report.Strengths) != 0 || report.Issues == nil || len(report.Issues) != 0 {
		return ErrGenerationReview
	}
	if _, err := time.Parse(time.RFC3339Nano, report.CreatedAt); err != nil {
		return ErrGenerationReview
	}
	var scene json.RawMessage
	payloads := make(map[string]json.RawMessage, len(stages))
	for _, stage := range stages {
		payload, err := artCritiqueResponsePayload(stage)
		if err != nil {
			return err
		}
		if stage.Name == "analyze_art_scene" {
			var value struct {
				Scene json.RawMessage `json:"scene"`
			}
			if json.Unmarshal(payload, &value) != nil || len(value.Scene) == 0 {
				return ErrGenerationReview
			}
			scene = value.Scene
			continue
		}
		payloads[stage.Name] = payload
	}
	if !artCritiqueValidScene(scene) {
		return ErrGenerationReview
	}
	var observed, delivered any
	if json.Unmarshal(scene, &observed) != nil || json.Unmarshal(reportFields["scene"], &delivered) != nil || !reflect.DeepEqual(observed, delivered) {
		return ErrGenerationReview
	}
	var sceneSummary struct {
		IntendedFocus *string `json:"intendedFocus"`
		ImageType     string  `json:"imageType"`
	}
	if json.Unmarshal(scene, &sceneSummary) != nil || sceneSummary.IntendedFocus == nil {
		return ErrGenerationReview
	}
	ordered, _, err := artCritiqueCandidatesOrdered(payloads, sceneSummary.ImageType)
	if err != nil || len(ordered) != 0 {
		return ErrGenerationReview
	}
	focus := *sceneSummary.IntendedFocus
	if focus == "未确定" {
		focus = "画面"
	}
	if report.Summary != "已完成对"+focus+"的多维检查，本轮未发现需要优先修改的可靠问题。" {
		return ErrGenerationReview
	}
	return nil
}
