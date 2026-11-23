package team

import (
	"mime/multipart"
	"net/http"
	"strings"
	"time"
	"unicode"

	"infinite-canvas/backend/internal/assets"
	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"

	"gorm.io/gorm"
)

type MediaView struct {
	ID         string               `json:"id"`
	Kind       string               `json:"kind"`
	Status     model.ResourceStatus `json:"status"`
	MimeType   string               `json:"mimeType"`
	Size       int64                `json:"size"`
	Width      int                  `json:"width"`
	Height     int                  `json:"height"`
	DurationMs int64                `json:"durationMs"`
	CreatedAt  time.Time            `json:"createdAt"`
}

func mediaView(resource model.Resource) MediaView {
	return MediaView{ID: resource.ID, Kind: resource.Kind, Status: resource.Status, MimeType: resource.MimeType, Size: resource.Size, Width: resource.Width, Height: resource.Height, DurationMs: resource.DurationMs, CreatedAt: resource.CreatedAt}
}

func (s *CanvasWorkspace) MediaEnabled() bool {
	return s != nil && s.resources != nil && s.policy != nil
}

func (s *CanvasWorkspace) MediaUploadBodyLimit() (int64, error) {
	policy, err := s.policy.RuntimePolicy()
	if err != nil {
		return 0, err
	}
	return (policy.Resource.ResourceUploadMB << 20) + (1 << 20), nil
}

func (s *CanvasWorkspace) CheckMediaWrite(token string) error {
	_, err := s.mediaMember(token, true)
	return err
}

func (s *CanvasWorkspace) mediaMember(token string, write bool) (model.TeamMember, error) {
	var member model.TeamMember
	err := s.db.Transaction(func(tx *gorm.DB) error {
		var err error
		member, err = authenticate(tx, token)
		if err != nil {
			return err
		}
		roles := []string{RoleAdmin, RoleEditor, RoleViewer}
		if write {
			roles = []string{RoleAdmin, RoleEditor}
		}
		_, err = authorize(tx, member.TeamID, Principal{MemberID: member.ID}, roles...)
		return err
	})
	return member, err
}

func (s *CanvasWorkspace) Media(token string) ([]MediaView, error) {
	member, err := s.mediaMember(token, false)
	if err != nil {
		return nil, err
	}
	resources, err := s.resources.Resources(member.TeamID, 200)
	if err != nil {
		return nil, err
	}
	result := make([]MediaView, 0, len(resources))
	for _, resource := range resources {
		result = append(result, mediaView(resource))
	}
	return result, nil
}

func (s *CanvasWorkspace) MediaByID(token, resourceID string) (MediaView, error) {
	member, err := s.mediaMember(token, false)
	if err != nil {
		return MediaView{}, err
	}
	resource, err := s.resources.Resource(member.TeamID, resourceID)
	if err != nil {
		return MediaView{}, err
	}
	return mediaView(*resource), nil
}

func (s *CanvasWorkspace) UploadMedia(token string, header *multipart.FileHeader, kind string, width, height int, durationMs int64, operationID string) (MediaView, error) {
	member, err := s.mediaMember(token, true)
	if err != nil {
		return MediaView{}, err
	}
	kind = strings.TrimSpace(kind)
	operationID = strings.TrimSpace(operationID)
	if header == nil || header.Size <= 0 || (kind != "image" && kind != "video" && kind != "audio" && kind != "file") || width < 0 || height < 0 || durationMs < 0 || operationID == "" || len(operationID) > 128 || strings.IndexFunc(operationID, unicode.IsControl) >= 0 {
		return MediaView{}, ErrInvalid
	}
	resource, err := s.resources.UploadLocalResource(member.TeamID, header, kind, width, height, durationMs, "team-upload:"+operationID)
	if err != nil {
		return MediaView{}, err
	}
	if resource.Kind != kind || resource.Size != header.Size {
		return MediaView{}, kernel.NewAppError(http.StatusConflict, "上传编号已用于其他文件，请重新选择文件")
	}
	return mediaView(*resource), nil
}

func (s *CanvasWorkspace) OpenMedia(token, resourceID, rangeHeader string) (*assets.ResourceStream, error) {
	member, err := s.mediaMember(token, false)
	if err != nil {
		return nil, err
	}
	return s.resources.OpenRange(member.TeamID, resourceID, rangeHeader)
}
