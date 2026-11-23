package operations

import (
	"errors"
	"strings"

	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/model"
)

func (d *teamTextDomain) AdmitTeamStoryboard(userID, canvasID string, input generation.Input) (*model.Task, generation.Input, error) {
	if d.binder.CreateTask == nil || len(input.Metadata) != 1 {
		return nil, generation.Input{}, errors.New("分镜文本任务参数无效")
	}
	operationID, ok := input.Metadata["clientOperationId"].(string)
	if !ok || strings.TrimSpace(operationID) == "" {
		return nil, generation.Input{}, errors.New("分镜文本任务缺少操作编号")
	}
	return d.binder.CreateTask(d.tx, userID, canvasID, input)
}
