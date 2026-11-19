package operations

import (
	"bytes"
	"encoding/json"
	"errors"
	"strings"

	"infinite-canvas/backend/internal/canvas"
	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/modelcatalog"
	"infinite-canvas/backend/internal/repository"
	localtask "infinite-canvas/backend/internal/task"

	"gorm.io/gorm"
)

func ResolveTeamTextModel(modelKey string, load func() (modelcatalog.AssistantConfigSnapshot, error), build func(GenerationTarget) (map[string]any, error), resolve func(generation.Config) (generation.Config, error)) (generation.Config, int64, error) {
	snapshot, err := load()
	if err != nil {
		return generation.Config{}, 0, err
	}
	channelID, modelID := modelcatalog.SplitModelKey(modelKey)
	if channelID == "" || modelID == "" {
		return generation.Config{}, 0, errors.New("文本模型不可用")
	}
	valid := false
	for _, channel := range snapshot.Channels {
		if channel.ID != channelID || !channel.Enabled {
			continue
		}
		listed := false
		for _, name := range channel.Models {
			if name == modelID {
				listed = true
				break
			}
		}
		for _, profile := range channel.ModelProfiles {
			if listed && profile.Model == modelID && strings.TrimSpace(profile.Capability) == "text" && strings.TrimSpace(profile.Protocol) == string(model.ChannelInterfaceChatCompletion) {
				valid = true
				break
			}
		}
	}
	if !valid {
		return generation.Config{}, 0, errors.New("文本模型或协议不支持团队积分结算")
	}
	values, err := build(GenerationTarget{Kind: "text", ModelKey: modelKey})
	if err != nil {
		return generation.Config{}, 0, err
	}
	encoded, err := json.Marshal(values)
	if err != nil {
		return generation.Config{}, 0, err
	}
	var config generation.Config
	if err := json.Unmarshal(encoded, &config); err != nil {
		return generation.Config{}, 0, err
	}
	config, err = resolve(config)
	if err != nil {
		return generation.Config{}, 0, err
	}
	current, err := load()
	if err != nil || current.Revision != snapshot.Revision {
		return generation.Config{}, 0, errors.New("模型配置已变化，请重新报价")
	}
	return config, snapshot.Revision, nil
}

type TeamTextDomainBinder struct {
	Base       DomainBinder
	Load       func() (modelcatalog.AssistantConfigSnapshot, error)
	Build      func(GenerationTarget) (map[string]any, error)
	Resolve    func(generation.Config) (generation.Config, error)
	CreateTask func(*gorm.DB, string, string, generation.Input) (*model.Task, generation.Input, error)
}

func (b TeamTextDomainBinder) BindDomain(tx *gorm.DB) Domain {
	return &teamTextDomain{Domain: b.Base.BindDomain(tx), tx: tx, binder: b}
}

type teamTextDomain struct {
	Domain
	tx     *gorm.DB
	binder TeamTextDomainBinder
}

func (d *teamTextDomain) TeamTextModel(key string) (generation.Config, int64, error) {
	return ResolveTeamTextModel(key, d.binder.Load, d.binder.Build, d.binder.Resolve)
}

func (d *teamTextDomain) AdmitTeamText(userID, canvasID, nodeID, operationID string, input generation.Input, revision int64) (*model.Task, generation.Input, error) {
	create := func(userID, canvasID string, input generation.Input) (*model.Task, generation.Input, error) {
		return d.binder.CreateTask(d.tx, userID, canvasID, input)
	}
	return AdmitTeamText(d.Domain, create, userID, canvasID, nodeID, operationID, input, revision)
}

type TeamTaskDependenciesFactory func(*gorm.DB) (*repository.Repository, localtask.Dependencies, error)

type TeamTextTaskDependencies struct {
	Tx      *gorm.DB
	Repo    *repository.Repository
	Task    localtask.Dependencies
	Decrypt func(string) (string, error)
	Resolve func(generation.Config) (generation.Config, error)
}

func TeamTextTaskCreator(factory TeamTaskDependenciesFactory, decrypt func(string) (string, error), resolve func(generation.Config) (generation.Config, error)) func(*gorm.DB, string, string, generation.Input) (*model.Task, generation.Input, error) {
	return func(tx *gorm.DB, userID, canvasID string, input generation.Input) (*model.Task, generation.Input, error) {
		if tx == nil {
			return nil, generation.Input{}, errors.New("文本任务需要业务事务")
		}
		repo, deps, err := factory(tx)
		if err != nil {
			return nil, generation.Input{}, err
		}
		return CreateTeamTextTask(TeamTextTaskDependencies{Tx: tx, Repo: repo, Task: deps, Decrypt: decrypt, Resolve: resolve}, userID, canvasID, input)
	}
}

func CreateTeamTextTask(deps TeamTextTaskDependencies, userID, canvasID string, input generation.Input) (*model.Task, generation.Input, error) {
	if deps.Tx == nil || deps.Repo == nil || deps.Decrypt == nil || deps.Resolve == nil {
		return nil, generation.Input{}, errors.New("文本任务需要业务事务")
	}
	encoded, err := json.Marshal(input)
	if err != nil {
		return nil, generation.Input{}, err
	}
	var taskInput map[string]any
	if err := json.Unmarshal(encoded, &taskInput); err != nil {
		return nil, generation.Input{}, err
	}
	domain := localtask.NewService(localtask.NewStore(deps.Repo), deps.Task)
	task, err := domain.CreateTask(userID, localtask.CreateRequest{ProjectID: canvasID, Type: "canvas_text", Prompt: input.Prompt, Input: taskInput})
	if err != nil {
		return nil, generation.Input{}, err
	}
	var persisted model.Task
	if err := deps.Tx.Where("id = ? AND user_id = ? AND project_id = ?", task.ID, userID, canvasID).First(&persisted).Error; err != nil {
		return nil, generation.Input{}, err
	}
	plain, err := deps.Decrypt(persisted.InputJSON)
	if err != nil {
		return nil, generation.Input{}, err
	}
	var admitted generation.Input
	if err := json.Unmarshal([]byte(plain), &admitted); err != nil {
		return nil, generation.Input{}, err
	}
	admitted.Config, err = deps.Resolve(admitted.Config)
	if err != nil {
		return nil, generation.Input{}, err
	}
	return &persisted, admitted, nil
}

func AdmitTeamText(domain Domain, create func(string, string, generation.Input) (*model.Task, generation.Input, error), userID, canvasID, nodeID, operationID string, input generation.Input, revision int64) (*model.Task, generation.Input, error) {
	raw, err := domain.UserCanvasProject(userID, canvasID)
	if err != nil {
		return nil, generation.Input{}, err
	}
	var doc map[string]any
	decoder := json.NewDecoder(bytes.NewReader(raw))
	decoder.UseNumber()
	if decoder.Decode(&doc) != nil || canvasRevision(doc) != revision {
		return nil, generation.Input{}, errors.New("画布已变化，请重新报价")
	}
	var target map[string]any
	nodes, _ := doc["nodes"].([]any)
	for _, value := range nodes {
		node, _ := value.(map[string]any)
		if node["id"] == nodeID {
			target = node
			break
		}
	}
	if target == nil || target["type"] != "text" {
		return nil, generation.Input{}, errors.New("文本节点不存在")
	}
	metadata, _ := target["metadata"].(map[string]any)
	if metadata == nil {
		return nil, generation.Input{}, errors.New("文本节点参数无效")
	}
	input.Metadata = map[string]any{"nodeId": nodeID, "sourceNodeId": nodeID, "outputNodeIds": []string{nodeID}, "source": "canvas", "clientOperationId": operationID}
	task, admitted, err := create(userID, canvasID, input)
	if err != nil {
		return nil, generation.Input{}, err
	}
	canvas.ClearGenerationAttemptMetadata(metadata)
	metadata["taskId"], metadata["taskStatus"], metadata["status"] = task.ID, string(task.Status), "loading"
	metadata["taskClientOperationId"], metadata["generationSubmissionState"] = operationID, "accepted"
	document, err := json.Marshal(doc)
	if err != nil {
		return nil, generation.Input{}, err
	}
	if _, _, err := domain.CommitUserCanvasDocument(userID, canvasID, revision, document); err != nil {
		return nil, generation.Input{}, err
	}
	return task, admitted, nil
}
