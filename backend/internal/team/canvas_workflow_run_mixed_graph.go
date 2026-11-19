package team

import (
	"strings"

	cw "infinite-canvas/backend/internal/canvasworkflow"
)

// A text input is frozen once for the whole run. Only the image targeted by
// its prompt edge carries this snapshot in the persisted step data.
type workflowTextGraphInput struct {
	Node         cw.Node `json:"node"`
	Target       string  `json:"targetNodeId"`
	CanvasNodeID string  `json:"canvasNodeId,omitempty"`
	Value        string  `json:"value,omitempty"`
}

func splitWorkflowTextGraph(definition cw.Definition) (cw.Definition, *workflowTextGraphInput, error) {
	if _, err := cw.Validate(definition); err != nil {
		return cw.Definition{}, nil, cw.BadRequest(err.Error())
	}
	var input *workflowTextGraphInput
	images := make([]cw.Node, 0, len(definition.Nodes))
	for _, node := range definition.Nodes {
		if node.Role == "input" && node.MediaType == "text" {
			if input != nil || node.Text != "" || node.UseDefault || node.ResourceID != "" || node.SourceTaskID != "" || node.OperationID != "" || node.OperationVersion != 0 || node.VideoDurationSourceNodeID != "" || len(node.Config) != 0 {
				return cw.Definition{}, nil, cw.BadRequest("团队工作流只支持一个空默认值的文本输入")
			}
			input = &workflowTextGraphInput{Node: node}
		} else {
			images = append(images, node)
		}
	}
	if input == nil {
		return definition, nil, nil
	}
	edges := make([]cw.Edge, 0, len(definition.Edges))
	for _, edge := range definition.Edges {
		if edge.From == input.Node.ID || edge.To == input.Node.ID {
			if edge.From != input.Node.ID || edge.FromPort != "output" || edge.ToPort != "prompt" || input.Target != "" {
				return cw.Definition{}, nil, cw.BadRequest("文本输入必须连接一个图片提示词")
			}
			input.Target = edge.To
			continue
		}
		edges = append(edges, edge)
	}
	if input.Target == "" {
		return cw.Definition{}, nil, cw.BadRequest("文本输入必须连接一个图片提示词")
	}
	for _, id := range definition.OutputNodeIDs {
		if id == input.Node.ID {
			return cw.Definition{}, nil, cw.BadRequest("工作流输出必须是图片")
		}
	}
	definition.Nodes, definition.Edges = images, edges
	return definition, input, nil
}

func workflowGraphPrompt(graph workflowImageGraph, node cw.Node) (string, error) {
	prompt, _ := node.Config["prompt"].(string)
	if graph.Text != nil && graph.Text.Target == node.ID {
		return teamWorkflowTextPrompt(prompt, graph.Text.Node.ID, graph.Text.Value)
	}
	return prompt, nil
}

func workflowGraphTextMatches(slots map[string]map[string]any, graph workflowImageGraph, instanceID string) error {
	if graph.Text == nil {
		return nil
	}
	slot := slots[graph.Text.Node.ID]
	if slot == nil || slot["id"] != graph.Text.CanvasNodeID {
		return ErrGenerationChanged
	}
	parent, _ := slot["parentId"].(string)
	value, err := teamWorkflowTextValue(slot, graph.Text.Node, instanceID, parent)
	if err != nil || value != graph.Text.Value || strings.TrimSpace(value) == "" {
		return ErrGenerationChanged
	}
	return nil
}
