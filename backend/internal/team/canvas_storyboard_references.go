package team

import (
	"encoding/json"
	"strings"
	"unicode"

	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/operations"

	"gorm.io/gorm"
)

type storyboardLibraryReference struct {
	ID       string `json:"id"`
	Revision string `json:"revision"`
	Text     string `json:"text"`
}

type storyboardReferenceResolver func(string) (storyboardLibraryReference, error)

func storyboardReferences(tx *gorm.DB, domain operations.Domain, teamID string, lock bool) storyboardReferenceResolver {
	return func(id string) (storyboardLibraryReference, error) {
		invalid := func() (storyboardLibraryReference, error) {
			return storyboardLibraryReference{}, kernel.BadAuthRequest("团队素材不可用、未保存或不属于当前团队，请重新选择")
		}
		if id == "" || len(id) > 80 || strings.TrimSpace(id) != id || strings.IndexFunc(id, unicode.IsSpace) >= 0 || strings.IndexFunc(id, unicode.IsControl) >= 0 {
			return invalid()
		}
		if lock {
			locked := tx.Model(&model.Asset{}).Where("id = ? AND user_id = ?", id, teamID).UpdateColumn("id", gorm.Expr("id"))
			if locked.Error != nil {
				return storyboardLibraryReference{}, locked.Error
			}
			if locked.RowsAffected != 1 {
				return invalid()
			}
		}
		var record model.Asset
		if err := tx.Select("id", "user_id", "kind", "status").Where("id = ? AND user_id = ?", id, teamID).First(&record).Error; err != nil {
			if err == gorm.ErrRecordNotFound {
				return invalid()
			}
			return storyboardLibraryReference{}, err
		}
		raw, err := domain.UserAsset(teamID, id)
		if err != nil {
			return invalid()
		}
		var document struct {
			ID       string   `json:"id"`
			Kind     string   `json:"kind"`
			Title    string   `json:"title"`
			Category string   `json:"category"`
			Status   string   `json:"status"`
			Note     string   `json:"note"`
			Tags     []string `json:"tags"`
			Data     struct {
				Content    string `json:"content"`
				StorageKey string `json:"storageKey"`
				MimeType   string `json:"mimeType"`
			} `json:"data"`
		}
		if json.Unmarshal(raw, &document) != nil || document.ID != id || document.Kind != record.Kind || document.Status == "archived" || string(record.Status) == "archived" || len(document.Title) > 1000 || len(document.Category) > 256 || len(document.Note) > 20000 || len(document.Tags) > 100 {
			return invalid()
		}
		var text string
		revision := assetRevision(raw)
		switch document.Kind {
		case "text":
			content := strings.TrimSpace(document.Data.Content)
			if content == "" || len(content) > 200000 || storyboardMention.MatchString(content) || unsupportedStoryboardMention.MatchString(content) || strings.Contains(content, "@[skill:") {
				return invalid()
			}
			text = "【团队文字素材：" + document.Title + "】\n" + content
		case "image", "video", "audio":
			key := document.Data.StorageKey
			resourceID := strings.TrimPrefix(key, "resource:")
			if resourceID == key || resourceID == "" || strings.TrimSpace(resourceID) != resourceID || strings.ContainsAny(resourceID, "/\\") {
				return invalid()
			}
			if lock {
				locked := tx.Model(&model.Resource{}).Where("id = ? AND user_id = ?", resourceID, teamID).UpdateColumn("id", gorm.Expr("id"))
				if locked.Error != nil {
					return storyboardLibraryReference{}, locked.Error
				}
				if locked.RowsAffected != 1 {
					return invalid()
				}
			}
			var resource model.Resource
			if err := tx.Select("id", "user_id", "kind", "status", "mime_type", "size", "e_tag", "updated_at").Where("id = ? AND user_id = ?", resourceID, teamID).First(&resource).Error; err != nil {
				return invalid()
			}
			mime := strings.ToLower(strings.TrimSpace(resource.MimeType))
			declared := strings.ToLower(strings.TrimSpace(document.Data.MimeType))
			if resource.Kind != document.Kind || resource.Status != model.ResourceStatusReady || resource.Size < 1 || !strings.HasPrefix(mime, document.Kind+"/") || (declared != "" && declared != "application/octet-stream" && declared != mime) {
				return invalid()
			}
			for _, tag := range document.Tags {
				if len(tag) > 256 {
					return invalid()
				}
			}
			description, err := json.Marshal(map[string]any{"type": document.Kind, "title": document.Title, "category": document.Category, "tags": document.Tags, "note": document.Note})
			if err != nil {
				return storyboardLibraryReference{}, err
			}
			text = "【团队媒体素材的文字信息，模型不可读取媒体内容】\n" + string(description)
			revision, err = storyboardDigest([]any{revision, resource.ID, resource.Kind, resource.Status, mime, resource.Size, resource.ETag, resource.UpdatedAt})
			if err != nil {
				return storyboardLibraryReference{}, err
			}
		default:
			return invalid()
		}
		return storyboardLibraryReference{ID: id, Revision: revision, Text: text}, nil
	}
}
