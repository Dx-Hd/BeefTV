package task

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"hash"
	"io"
	"net"
	"net/url"
	"strings"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"
	"infinite-canvas/backend/internal/transcription"

	"gorm.io/gorm"
)

const TeamTranscriptionOperation = "team_transcription"

var ErrTeamTranscriptionChanged = errors.New("团队画布、成员权限或素材已变化，请重新确认")

type TeamTranscriptionScope struct {
	TeamID              string `json:"teamId"`
	MemberID            string `json:"memberId"`
	CanvasID            string `json:"canvasId"`
	CanvasRevision      int64  `json:"canvasRevision"`
	NodeID              string `json:"nodeId"`
	ResourceID          string `json:"resourceId"`
	ResourceFingerprint string `json:"resourceFingerprint"`
	ContentSHA256       string `json:"contentSha256"`
	ServiceFingerprint  string `json:"serviceFingerprint"`
	OperationID         string `json:"operationId"`
}

type TeamTranscriptionInput struct {
	ResourceID        string                 `json:"resourceId"`
	Language          string                 `json:"language"`
	TeamTranscription TeamTranscriptionScope `json:"teamTranscription"`
	Metadata          map[string]string      `json:"metadata"`
}

func TeamWhisperFingerprint(baseURL string) string {
	digest := sha256.Sum256([]byte(strings.TrimRight(strings.TrimSpace(baseURL), "/")))
	return hex.EncodeToString(digest[:])
}

func TeamWhisperConfigError(baseURL string) error {
	baseURL = strings.TrimSpace(baseURL)
	if baseURL == "" {
		return errors.New("未配置本地转写服务：请先设置 CANVAS_WHISPER_BASE_URL 指向本机 whisper.cpp 服务")
	}
	u, err := url.Parse(baseURL)
	if err != nil || (u.Scheme != "http" && u.Scheme != "https") || u.Hostname() == "" || u.User != nil || u.RawQuery != "" || u.Fragment != "" {
		return errors.New("本地转写服务配置无效，请检查本机 whisper.cpp 服务地址")
	}
	host := strings.ToLower(u.Hostname())
	ip := net.ParseIP(host)
	if host != "localhost" && (ip == nil || !ip.IsLoopback()) {
		return errors.New("团队本地转写只支持本机 whisper.cpp 服务地址")
	}
	return nil
}

func TeamTranscriptionTarget(tx *gorm.DB, teamID, canvasID, nodeID, resourceID string) (int64, model.Resource, string, error) {
	var canvas model.CanvasProject
	var resource model.Resource
	if err := tx.Where("id = ? AND user_id = ?", canvasID, teamID).First(&canvas).Error; err != nil {
		return 0, resource, "", ErrTeamTranscriptionChanged
	}
	if canvas.Revision < 1 {
		return 0, resource, "", ErrTeamTranscriptionChanged
	}
	if canvas.ProjectID != "" {
		var project model.Project
		if err := tx.Where("id = ? AND user_id = ? AND status = ?", canvas.ProjectID, teamID, model.ProjectStatusActive).First(&project).Error; err != nil {
			return 0, resource, "", ErrTeamTranscriptionChanged
		}
	}
	var document struct {
		Nodes []struct {
			ID       string `json:"id"`
			Type     string `json:"type"`
			Metadata struct {
				StorageKey string `json:"storageKey"`
				AssetID    string `json:"assetId"`
			} `json:"metadata"`
		} `json:"nodes"`
	}
	if json.Unmarshal([]byte(canvas.PayloadJSON), &document) != nil {
		return 0, resource, "", ErrTeamTranscriptionChanged
	}
	kind, assetID, matches := "", "", 0
	for _, node := range document.Nodes {
		if node.ID == nodeID {
			matches++
			if (node.Type == "audio" || node.Type == "video") && node.Metadata.StorageKey == "resource:"+resourceID {
				kind, assetID = node.Type, node.Metadata.AssetID
			}
		}
	}
	if matches != 1 || kind == "" || assetID == "" {
		return 0, resource, "", ErrTeamTranscriptionChanged
	}
	var asset model.Asset
	if err := tx.Where("id = ? AND user_id = ? AND kind = ? AND status <> ?", assetID, teamID, kind, model.AssetVersionStatusArchived).First(&asset).Error; err != nil {
		return 0, resource, "", ErrTeamTranscriptionChanged
	}
	var assetDocument struct {
		Data struct {
			StorageKey string `json:"storageKey"`
		} `json:"data"`
	}
	if json.Unmarshal([]byte(asset.PayloadJSON), &assetDocument) != nil || assetDocument.Data.StorageKey != "resource:"+resourceID {
		return 0, resource, "", ErrTeamTranscriptionChanged
	}
	if err := tx.Where("id = ? AND user_id = ? AND status = ? AND kind = ?", resourceID, teamID, model.ResourceStatusReady, kind).First(&resource).Error; err != nil || resource.Size <= 0 || !transcription.IsTranscribableMIME(resource.MimeType) || !strings.HasPrefix(strings.ToLower(resource.MimeType), kind+"/") {
		return 0, resource, "", ErrTeamTranscriptionChanged
	}
	encoded, err := json.Marshal(struct {
		ID, UserID, Kind, Provider, Endpoint, Bucket, StorageSettingID, ObjectKey, MIME, ETag, AssetID, AssetPayload string
		Size                                                                                                         int64
		UpdatedAt                                                                                                    string
	}{resource.ID, resource.UserID, resource.Kind, resource.Provider, resource.Endpoint, resource.Bucket, resource.StorageSettingID, resource.ObjectKey, resource.MimeType, resource.ETag, asset.ID, asset.PayloadJSON, resource.Size, resource.UpdatedAt.UTC().Format("2006-01-02T15:04:05.999999999Z07:00")})
	if err != nil {
		return 0, resource, "", err
	}
	digest := sha256.Sum256(encoded)
	return canvas.Revision, resource, hex.EncodeToString(digest[:]), nil
}

func ValidateTeamTranscriptionSnapshot(tx *gorm.DB, current *model.Task) (TeamTranscriptionInput, error) {
	var input TeamTranscriptionInput
	if current == nil || current.Type != model.TaskTypeTimelineTranscription || current.Operation != TeamTranscriptionOperation || current.Provider != LocalExecutorTranscriptionProvider || current.Model != LocalExecutorTranscriptionModel {
		return input, ErrTeamTranscriptionChanged
	}
	var probe struct {
		Model          string `json:"model"`
		ManagedTokenID string `json:"managedTokenId"`
	}
	if json.Unmarshal([]byte(current.InputJSON), &input) != nil || json.Unmarshal([]byte(current.InputJSON), &probe) != nil || probe.Model != "" || probe.ManagedTokenID != "" {
		return input, ErrTeamTranscriptionChanged
	}
	scope := input.TeamTranscription
	if scope.TeamID == "" || scope.MemberID == "" || scope.CanvasID == "" || scope.NodeID == "" || scope.ResourceID == "" || scope.OperationID == "" || input.ResourceID != scope.ResourceID || current.UserID != scope.TeamID || current.ProjectID != scope.CanvasID || len(scope.ContentSHA256) != 64 || len(scope.ServiceFingerprint) != 64 {
		return input, ErrTeamTranscriptionChanged
	}
	if _, err := hex.DecodeString(scope.ContentSHA256); err != nil {
		return input, ErrTeamTranscriptionChanged
	}
	var member model.TeamMember
	if err := tx.Where("id = ? AND team_id = ? AND active = ? AND role IN ?", scope.MemberID, scope.TeamID, true, []string{"admin", "editor"}).First(&member).Error; err != nil {
		return input, ErrTeamTranscriptionChanged
	}
	var team model.Team
	if err := tx.Select("id").Where("id = ?", scope.TeamID).First(&team).Error; err != nil {
		return input, ErrTeamTranscriptionChanged
	}
	revision, _, fingerprint, err := TeamTranscriptionTarget(tx, scope.TeamID, scope.CanvasID, scope.NodeID, scope.ResourceID)
	if err != nil || revision != scope.CanvasRevision || fingerprint != scope.ResourceFingerprint {
		return input, ErrTeamTranscriptionChanged
	}
	return input, nil
}

func PrepareTeamTranscriptionExecutor(repo *repository.Repository, current *model.Task, executor *transcription.Executor) error {
	if current == nil || current.Operation != TeamTranscriptionOperation {
		return nil
	}
	if repo == nil || repo.DB() == nil || executor == nil || executor.Media == nil || executor.Client == nil {
		return ErrTeamTranscriptionChanged
	}
	if err := TeamWhisperConfigError(executor.Client.BaseURL); err != nil {
		return err
	}
	input, err := ValidateTeamTranscriptionSnapshot(repo.DB(), current)
	if err != nil {
		return err
	}
	if TeamWhisperFingerprint(executor.Client.BaseURL) != input.TeamTranscription.ServiceFingerprint {
		return errors.New("本地转写服务配置已变化，请重新提交转写")
	}
	executor.Media = teamTranscriptionMedia{inner: executor.Media, resourceID: input.ResourceID, digest: input.TeamTranscription.ContentSHA256}
	return nil
}

type teamTranscriptionMedia struct {
	inner      transcription.MediaOpener
	resourceID string
	digest     string
}

func (m teamTranscriptionMedia) Open(ctx context.Context, resourceID string) (transcription.Media, io.ReadCloser, error) {
	if resourceID != m.resourceID {
		return transcription.Media{}, nil, ErrTeamTranscriptionChanged
	}
	media, reader, err := m.inner.Open(ctx, resourceID)
	if err != nil || reader == nil {
		return media, reader, err
	}
	return media, &teamTranscriptionReader{ReadCloser: reader, hash: sha256.New(), expected: m.digest}, nil
}

type teamTranscriptionReader struct {
	io.ReadCloser
	hash     hash.Hash
	expected string
}

func (r *teamTranscriptionReader) Read(p []byte) (int, error) {
	n, err := r.ReadCloser.Read(p)
	_, _ = r.hash.Write(p[:n])
	if err == io.EOF && fmt.Sprintf("%x", r.hash.Sum(nil)) != r.expected {
		return n, ErrTeamTranscriptionChanged
	}
	return n, err
}
