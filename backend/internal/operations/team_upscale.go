package operations

import (
	"context"
	"encoding/json"
	"errors"
	"io"

	"infinite-canvas/backend/internal/beeftv"
	"infinite-canvas/backend/internal/canvas"
	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/model"
	localtask "infinite-canvas/backend/internal/task"

	"gorm.io/gorm"
)

type TeamUpscaleTask struct {
	CanvasID         string
	CanvasRevision   int64
	ProcessorNodeID  string
	SourceNodeID     string
	OutputNodeID     string
	ResourceID       string
	MediaType        string
	SourceMIME       string
	SourceSize       int64
	SourceWidth      int64
	SourceHeight     int64
	SourceDurationMs int64
	ModelID          string
	Scale            int
	OutputFormat     string
	OperationKey     string
}

type TeamUpscaleAdmission interface {
	CreateTeamUpscaleTask(teamID string, input TeamUpscaleTask) (*model.Task, error)
}

type TeamUpscaleDomainBinder struct {
	Base       DomainBinder
	Config     func(string) (generation.Config, error)
	CreateTask func(*gorm.DB, string, string, generation.Input) (*model.Task, error)
	Recover    func(context.Context, string, string) (*model.Task, error)
}

type TeamUpscaleRecovery interface {
	RecoverTeamUpscale(context.Context, string, string) (*model.Task, error)
}

func TeamUpscaleTaskCreator(factory TeamTaskDependenciesFactory) func(*gorm.DB, string, string, generation.Input) (*model.Task, error) {
	return func(tx *gorm.DB, teamID, canvasID string, input generation.Input) (*model.Task, error) {
		if tx == nil {
			return nil, errors.New("团队超分任务需要业务事务")
		}
		repo, deps, err := factory(tx)
		if err != nil {
			return nil, err
		}
		encoded, err := json.Marshal(input)
		if err != nil {
			return nil, err
		}
		var payload map[string]any
		if err := json.Unmarshal(encoded, &payload); err != nil {
			return nil, err
		}
		domain := localtask.NewService(localtask.NewStore(repo), deps)
		if input.Mode != "image" && input.Mode != "video" {
			return nil, errors.New("超分素材类型无效")
		}
		return domain.CreateTask(teamID, localtask.CreateRequest{ProjectID: canvasID, Type: "canvas_" + input.Mode, Operation: "media.upscale.topaz", Prompt: input.Prompt, Model: input.Config.Model, Provider: "beeftv", Input: payload})
	}
}

func (b TeamUpscaleDomainBinder) BindDomain(tx *gorm.DB) Domain {
	return &teamUpscaleDomain{Domain: b.Base.BindDomain(tx), tx: tx, binder: b}
}

type teamUpscaleDomain struct {
	Domain
	tx     *gorm.DB
	binder TeamUpscaleDomainBinder
}

func (d *teamUpscaleDomain) OpenMediaResource(ctx context.Context, userID, resourceID string) (io.ReadCloser, error) {
	opener, ok := d.Domain.(MediaSourceOpener)
	if !ok {
		return nil, errors.New("团队素材读取不可用")
	}
	return opener.OpenMediaResource(ctx, userID, resourceID)
}

func (d *teamUpscaleDomain) RecoverTeamUpscale(ctx context.Context, teamID, taskID string) (*model.Task, error) {
	if d.binder.Recover == nil {
		return nil, errors.New("团队超分原任务查询不可用")
	}
	return d.binder.Recover(ctx, teamID, taskID)
}

func (d *teamUpscaleDomain) CreateTeamUpscaleTask(teamID string, input TeamUpscaleTask) (*model.Task, error) {
	if d.tx == nil || d.binder.Config == nil || d.binder.CreateTask == nil {
		return nil, errors.New("团队超分事务准入不可用")
	}
	return AdmitTeamUpscale(d.Domain, d.binder.Config, func(userID, canvasID string, input generation.Input) (*model.Task, error) {
		return d.binder.CreateTask(d.tx, userID, canvasID, input)
	}, teamID, input)
}

func AdmitTeamUpscale(domain Domain, config func(string) (generation.Config, error), create func(string, string, generation.Input) (*model.Task, error), teamID string, input TeamUpscaleTask) (*model.Task, error) {
	raw, err := domain.UserCanvasProject(teamID, input.CanvasID)
	if err != nil {
		return nil, err
	}
	var doc struct {
		Revision int64            `json:"revision"`
		Nodes    []map[string]any `json:"nodes"`
	}
	if json.Unmarshal(raw, &doc) != nil || doc.Revision != input.CanvasRevision {
		return nil, Conflict("upscale_canvas_changed", "画布已变化，请重新确认", nil)
	}
	var output map[string]any
	for _, node := range doc.Nodes {
		if node["id"] == input.OutputNodeID {
			if output != nil {
				return nil, errors.New("目标节点不唯一")
			}
			output = node
		}
	}
	if (input.MediaType != "image" && input.MediaType != "video") || output == nil || output["type"] != input.MediaType {
		return nil, errors.New("超分目标节点不存在")
	}
	metadata, _ := output["metadata"].(map[string]any)
	if metadata == nil {
		metadata = map[string]any{}
		output["metadata"] = metadata
	}
	for _, key := range []string{"content", "storageKey", "taskId", "taskClientOperationId", "generationSubmissionState"} {
		if value, _ := metadata[key].(string); value != "" {
			return nil, Conflict("upscale_target_busy", "超分目标已被使用", nil)
		}
	}
	resolved, err := config(input.ModelID)
	if err != nil {
		return nil, err
	}
	resolved.MediaProtocolVersion = beeftv.MediaProtocolVersion
	format := input.OutputFormat
	if input.MediaType == "video" {
		if format != "mp4" || input.SourceDurationMs <= 0 || input.SourceDurationMs > 300000 {
			return nil, errors.New("视频超分参数无效")
		}
		format = ""
	}
	prepared := generation.Input{Mode: input.MediaType, Prompt: "AI 超分", Config: resolved, Upscale: &generation.UpscaleOptions{Factor: input.Scale, OutputFormat: format}, Metadata: map[string]any{"nodeId": input.OutputNodeID, "sourceNodeId": input.SourceNodeID, "source": "canvas", "operation": "media.upscale.topaz", "clientOperationId": input.OperationKey}}
	media := []generation.Media{{ID: input.SourceNodeID, StorageKey: "resource:" + input.ResourceID, MimeType: input.SourceMIME, Bytes: input.SourceSize, Width: int(input.SourceWidth), Height: int(input.SourceHeight), DurationMs: input.SourceDurationMs}}
	if input.MediaType == "image" {
		prepared.ReferenceImages = media
	} else {
		prepared.ReferenceVideos = media
	}
	task, err := create(teamID, input.CanvasID, prepared)
	if err != nil {
		return nil, err
	}
	if task == nil {
		return nil, errors.New("超分任务未创建")
	}
	canvas.ClearGenerationAttemptMetadata(metadata)
	metadata["taskId"], metadata["taskStatus"], metadata["status"] = task.ID, string(task.Status), "loading"
	metadata["taskClientOperationId"], metadata["generationSubmissionState"] = input.OperationKey, "accepted"
	metadata["generatedFromNodeId"], metadata["generatedFromProcessingNodeId"] = input.SourceNodeID, input.ProcessorNodeID
	var document map[string]any
	if err := json.Unmarshal(raw, &document); err != nil {
		return nil, err
	}
	document["nodes"] = doc.Nodes
	updated, err := json.Marshal(document)
	if err != nil {
		return nil, err
	}
	if _, _, err := domain.CommitUserCanvasDocument(teamID, input.CanvasID, input.CanvasRevision, updated); err != nil {
		return nil, err
	}
	return task, nil
}
