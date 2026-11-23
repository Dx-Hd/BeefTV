package team

import (
	"strings"

	cw "infinite-canvas/backend/internal/canvasworkflow"
	"infinite-canvas/backend/internal/operations"
)

// teamWorkflowTextImage accepts the personal workflow's whole-prompt text slot.
// The slot is copied into the image step under the canvas revision lock.
func teamWorkflowTextImage(definition cw.Definition) (cw.Node, cw.Node, bool, error) {
	if len(definition.Nodes) != 2 {
		return cw.Node{}, cw.Node{}, false, nil
	}
	var input, image cw.Node
	for _, node := range definition.Nodes {
		if node.Role == "input" && node.MediaType == "text" {
			if input.ID != "" {
				return cw.Node{}, cw.Node{}, true, cw.BadRequest("团队文本工作流仅支持一个文本输入")
			}
			input = node
		} else {
			image = node
		}
	}
	if input.ID == "" {
		return cw.Node{}, cw.Node{}, false, nil
	}
	if _, err := cw.Validate(definition); err != nil {
		return cw.Node{}, cw.Node{}, true, cw.BadRequest(err.Error())
	}
	if input.Text != "" || input.UseDefault || input.ResourceID != "" || input.SourceTaskID != "" || input.OperationID != "" || input.OperationVersion != 0 || input.VideoDurationSourceNodeID != "" || len(input.Config) != 0 || len(definition.Edges) != 1 || len(definition.OutputNodeIDs) != 1 || definition.OutputNodeIDs[0] != image.ID {
		return cw.Node{}, cw.Node{}, true, cw.BadRequest("团队文本工作流只支持空默认值的单个文本输入和图片输出")
	}
	edge := definition.Edges[0]
	if edge.From != input.ID || edge.To != image.ID || edge.FromPort != "output" || edge.ToPort != "prompt" {
		return cw.Node{}, cw.Node{}, true, cw.BadRequest("文本输入必须连接图片提示词")
	}
	if image.UseDefault {
		return cw.Node{}, cw.Node{}, true, cw.BadRequest("团队图片步骤不能包含预设素材")
	}
	if err := validateTeamWorkflowImageNode(image, true); err != nil {
		return cw.Node{}, cw.Node{}, true, err
	}
	return image, input, true, nil
}

func teamWorkflowTextValue(slot map[string]any, input cw.Node, instanceID, parentID string) (string, error) {
	if slot == nil || slot["type"] != "text" || slot["parentId"] != parentID {
		return "", cw.BadRequest("工作流文本输入槽不存在，请重新添加工作流")
	}
	metadata, _ := slot["metadata"].(map[string]any)
	binding, _ := metadata["workflowSlot"].(map[string]any)
	if binding["instanceId"] != instanceID || binding["nodeId"] != input.ID || binding["role"] != "input" || binding["mediaType"] != "text" {
		return "", cw.BadRequest("文本输入槽与模板不一致，请重新添加工作流")
	}
	value, _ := metadata["content"].(string)
	if strings.TrimSpace(value) == "" || len(value) > 1<<20 {
		return "", cw.BadRequest("请先填写工作流文本输入")
	}
	return value, nil
}

func teamWorkflowTextPrompt(template string, inputID, value string) (string, error) {
	token := cw.NodeMentionToken(inputID)
	prompt := value
	if strings.Contains(template, token) {
		prompt = strings.ReplaceAll(template, token, value)
	}
	if err := validateTeamWorkflowPrompt(prompt); err != nil {
		return "", err
	}
	return prompt, nil
}

func validateTeamWorkflowPrompt(prompt string) error {
	if len(prompt) > 1<<20 || operations.HasGenerationReferenceMention(prompt) || unsupportedTeamGenerationMention.MatchString(prompt) || strings.Contains(prompt, "@[skill:") || strings.Contains(prompt, "@技能") {
		return cw.BadRequest("动态提示词引用暂不支持团队工作流运行")
	}
	return nil
}
