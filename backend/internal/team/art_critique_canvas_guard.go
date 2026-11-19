package team

import (
	"bytes"
	"encoding/json"
	"fmt"
	"io"
	"reflect"
)

type artCritiqueCanvasBinding struct {
	ID       string `json:"id"`
	Type     string `json:"type"`
	Metadata struct {
		ArtCritique json.RawMessage `json:"artCritique"`
	} `json:"metadata"`
}

func artCritiqueValue(raw json.RawMessage) (any, error) {
	if len(raw) == 0 {
		return nil, nil
	}
	decoder := json.NewDecoder(bytes.NewReader(raw))
	decoder.UseNumber()
	var value any
	if decoder.Decode(&value) != nil || decoder.Decode(&struct{}{}) != io.EOF {
		return nil, ErrInvalid
	}
	return value, nil
}

func artCritiqueCleared(value any) bool {
	if value == nil {
		return true
	}
	state, ok := value.(map[string]any)
	return ok && len(state) == 2 && state["schemaVersion"] == json.Number("1") && state["status"] == "idle"
}

func artCritiqueCanvasNodes(raw json.RawMessage) ([]artCritiqueCanvasBinding, error) {
	var nodes []artCritiqueCanvasBinding
	if json.Unmarshal(raw, &nodes) != nil || nodes == nil {
		return nil, ErrInvalid
	}
	return nodes, nil
}

// currentDocument must be the destination canvas read under its team scope and save transaction; use nil for a new canvas.
func ValidateArtCritiqueCanvasNodes(currentDocument, incomingNodes json.RawMessage) error {
	incoming, err := artCritiqueCanvasNodes(incomingNodes)
	if err != nil {
		return err
	}
	previous := map[string][]artCritiqueCanvasBinding{}
	if len(currentDocument) != 0 {
		var document struct {
			Nodes json.RawMessage `json:"nodes"`
		}
		if json.Unmarshal(currentDocument, &document) != nil {
			return ErrInvalid
		}
		current, err := artCritiqueCanvasNodes(document.Nodes)
		if err != nil {
			return err
		}
		for _, node := range current {
			previous[node.ID] = append(previous[node.ID], node)
		}
	}
	counts := make(map[string]int, len(incoming))
	for _, node := range incoming {
		counts[node.ID]++
	}
	for _, node := range incoming {
		value, err := artCritiqueValue(node.Metadata.ArtCritique)
		if err != nil {
			return err
		}
		if artCritiqueCleared(value) {
			continue
		}
		old := previous[node.ID]
		if node.ID == "" || counts[node.ID] != 1 || len(old) != 1 || node.Type != old[0].Type {
			return fmt.Errorf("%w：团队审美批改结果只能由原操作交付", ErrGenerationReview)
		}
		original, err := artCritiqueValue(old[0].Metadata.ArtCritique)
		if err != nil {
			return err
		}
		if !reflect.DeepEqual(value, original) {
			return fmt.Errorf("%w：团队审美批改结果只能由原操作交付", ErrGenerationReview)
		}
	}
	return nil
}
