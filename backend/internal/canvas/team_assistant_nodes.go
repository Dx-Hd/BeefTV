package canvas

import "encoding/json"

func CreateTeamAssistantNodes(doc map[string]any, drafts []NodeDraft) ([]CreatedNode, error) {
	raw, err := json.Marshal(doc)
	if err != nil {
		return nil, err
	}
	var layout map[string]any
	if err := json.Unmarshal(raw, &layout); err != nil {
		return nil, err
	}
	original := canvasDocNodes(doc)
	created, err := createCanvasNodes(layout, drafts)
	if err != nil {
		return nil, err
	}
	nodes := canvasDocNodes(layout)
	doc["nodes"] = append(original, nodes[len(original):]...)
	return created, nil
}
