package asset

import (
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"os"
	"path"
	"path/filepath"
	"sync"
	"time"

	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

var canvasImportQuotaOwners sync.Map

func (s *Service) canvasImportQuotaKey(userID, identity string) string {
	return s.writeSpace() + "\x00" + userID + "\x00" + identity
}

type CanvasImportFile struct {
	Kind       string
	MimeType   string
	Data       []byte
	Width      int
	Height     int
	DurationMs int64
	HasAudio   bool
}

type CanvasImportStageItem struct {
	Resource     model.Resource `json:"resource"`
	Identity     string         `json:"identity"`
	Day          string         `json:"day,omitempty"`
	Reserved     bool           `json:"reserved,omitempty"`
	Created      bool           `json:"created,omitempty"`
	FileIdentity string         `json:"fileIdentity,omitempty"`
	ContentHash  string         `json:"contentHash,omitempty"`
}

type CanvasImportStage struct {
	service *Service
	items   []CanvasImportStageItem
	files   []CanvasImportFile
	created []bool
}

func validCanvasImportID(value string) bool {
	if len(value) == 0 || len(value) > 36 {
		return false
	}
	for _, char := range value {
		if !(char >= 'a' && char <= 'z') && !(char >= 'A' && char <= 'Z') && !(char >= '0' && char <= '9') && char != '-' && char != '_' {
			return false
		}
	}
	return true
}

func (s *Service) PlanCanvasImport(userID string, files []CanvasImportFile) (*CanvasImportStage, error) {
	if s == nil || s.repo == nil || s.quota == nil {
		return nil, errors.New("团队资源暂存不可用")
	}
	if _, ok := s.blobs.(*FileStore); !ok {
		return nil, errors.New("当前资源存储不支持安全导入")
	}
	if !validCanvasImportID(userID) {
		return nil, errors.New("团队资源归属无效")
	}
	stage := &CanvasImportStage{service: s, files: files, created: make([]bool, len(files))}
	for _, file := range files {
		extensions := map[string]string{"image/png": "png", "image/jpeg": "jpg", "image/webp": "webp", "audio/wav": "wav", "audio/x-wav": "wav", "audio/mpeg": "mp3", "video/mp4": "mp4", "video/webm": "webm"}
		ext, ok := extensions[file.MimeType]
		if !ok || NormalizeKind("", file.MimeType) != file.Kind || len(file.Data) == 0 || file.Width < 0 || file.Height < 0 || file.DurationMs < 0 {
			return nil, errors.New("暂不支持该导入资源")
		}
		id := kernel.NewID()
		uploadKey := NormalizedUploadKey([]string{"team-canvas-import:" + id})
		now := time.Now().UTC()
		digest := sha256.Sum256(file.Data)
		stage.items = append(stage.items, CanvasImportStageItem{Identity: *uploadKey, ContentHash: hex.EncodeToString(digest[:]), Resource: model.Resource{
			ID: id, UserID: userID, Kind: file.Kind, Status: model.ResourceStatusReady,
			Provider: "local", ObjectKey: path.Join("users", userID, "canvas-import", id+"."+ext),
			MimeType: file.MimeType, Size: int64(len(file.Data)), Width: file.Width, Height: file.Height, DurationMs: file.DurationMs,
			UploadKey: uploadKey, CreatedAt: now, UpdatedAt: now,
		}})
	}
	return stage, nil
}

func (s *CanvasImportStage) Items() []CanvasImportStageItem {
	return append([]CanvasImportStageItem(nil), s.items...)
}

func CanvasImportLockIdentity(file *os.File) (string, error) {
	identity, links, err := canvasImportFileIdentity(file)
	if err != nil {
		return "", err
	}
	if links != 1 {
		return "", errors.New("导入锁文件身份无效")
	}
	return identity, nil
}

func (s *Service) CanvasImportRootIdentity() (string, error) {
	store, ok := s.blobs.(*FileStore)
	if !ok || store == nil {
		return "", errors.New("当前资源存储不支持安全导入")
	}
	if err := store.ensureSafeParent(store.root); err != nil {
		return "", err
	}
	file, err := os.Open(store.root)
	if err != nil {
		return "", err
	}
	defer file.Close()
	info, err := file.Stat()
	if err != nil || !info.IsDir() {
		return "", errors.New("团队资源目录身份无效")
	}
	identity, _, err := canvasImportFileIdentity(file)
	return identity, err
}

func (s *CanvasImportStage) Write() error {
	return s.WriteWithCheckpoint(nil)
}

func (s *CanvasImportStage) WriteWithCheckpoint(checkpoint func([]CanvasImportStageItem) error) error {
	store := s.service.blobs.(*FileStore)
	for index := range s.items {
		item := &s.items[index]
		identity := *item.Resource.UploadKey
		day, err := s.service.reserveUpload(item.Resource.UserID, item.Resource.Size, identity)
		if err != nil {
			return err
		}
		item.Day, item.Reserved = day, true
		if _, ok := s.service.quota.(interface {
			PendingBytes(string, string) (int64, bool)
		}); ok {
			canvasImportQuotaOwners.Store(s.service.canvasImportQuotaKey(item.Resource.UserID, item.Identity), s.service.quota)
		}
		if checkpoint != nil {
			if err := checkpoint(s.Items()); err != nil {
				return err
			}
		}
		created, err := writeCanvasImportObject(store, item.Resource.ObjectKey, bytes.NewReader(s.files[index].Data), func(fileID string) error {
			item.Created, item.FileIdentity = true, fileID
			if checkpoint != nil {
				return checkpoint(s.Items())
			}
			return nil
		})
		s.created[index] = created
		if err != nil {
			return err
		}
	}
	return nil
}

func writeCanvasImportObject(store *FileStore, objectKey string, source io.Reader, checkpoint func(string) error) (bool, error) {
	target, err := store.path(objectKey)
	if err != nil {
		return false, err
	}
	directory := filepath.Dir(target)
	if err := store.ensureSafeParent(directory); err != nil {
		return false, err
	}
	if err := os.MkdirAll(directory, 0o750); err != nil {
		return false, err
	}
	if err := store.ensureSafeParent(directory); err != nil {
		return false, err
	}
	file, err := os.OpenFile(target, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0o640)
	if err != nil {
		return false, err
	}
	fileID, links, err := canvasImportFileIdentity(file)
	if err == nil && links != 1 {
		err = errors.New("团队导入文件身份无效")
	}
	if err == nil {
		err = checkpoint(fileID)
	}
	if err == nil {
		_, err = io.Copy(file, source)
	}
	if err == nil {
		err = file.Sync()
	}
	if closeErr := file.Close(); err == nil {
		err = closeErr
	}
	if err == nil {
		err = syncDirectory(directory)
	}
	return true, err
}

func (s *CanvasImportStage) Publish(tx *gorm.DB) error {
	repo := repository.New(tx)
	for index := range s.items {
		if !s.created[index] {
			return errors.New("团队资源暂存尚未完成")
		}
		item := &s.items[index]
		if err := tx.Create(&item.Resource).Error; err != nil {
			return err
		}
		if err := repo.SaveResource(&item.Resource); err != nil {
			return err
		}
	}
	return nil
}

func (s *CanvasImportStage) Finish(committed bool) error {
	var failures []error
	for index := range s.items {
		item := &s.items[index]
		if !item.Reserved || item.Day == "" {
			if err := s.confirmQuotaReleased(item); err != nil {
				failures = append(failures, err)
			}
			continue
		}
		identity := *item.Resource.UploadKey
		if committed {
			s.service.quota.Commit(item.Resource.UserID, item.Resource.Size, identity)
			if err := s.confirmQuotaReleased(item); err != nil {
				failures = append(failures, err)
			}
			continue
		}
		if !s.created[index] {
			s.service.quota.Release(item.Resource.UserID, item.Day, item.Resource.Size, identity)
			if err := s.confirmQuotaReleased(item); err != nil {
				failures = append(failures, err)
			}
			continue
		}
		count, err := s.service.repo.ResourceStorageReferenceCount(&item.Resource, nil)
		if err != nil {
			failures = append(failures, err)
			continue
		}
		if count != 0 {
			owned, err := s.service.repo.ResourceForUser(item.Resource.UserID, item.Resource.ID)
			if err == nil && owned.Status == model.ResourceStatusReady && owned.Provider == item.Resource.Provider && owned.Endpoint == item.Resource.Endpoint && owned.Bucket == item.Resource.Bucket && owned.ObjectKey == item.Resource.ObjectKey && owned.Size == item.Resource.Size && owned.UploadKey != nil && *owned.UploadKey == identity {
				s.service.quota.Commit(item.Resource.UserID, item.Resource.Size, identity)
				if err := s.confirmQuotaReleased(item); err != nil {
					failures = append(failures, err)
				}
				continue
			}
			failures = append(failures, fmt.Errorf("团队导入暂存资源仍被引用"))
			continue
		}
		if s.created[index] {
			cleaned, err := s.service.rollbackCanvasImportFile(*item, s.files[index].Data)
			if err != nil {
				failures = append(failures, err)
				continue
			}
			if !cleaned {
				failures = append(failures, errors.New("导入文件状态尚无法确认"))
				continue
			}
		}
		s.service.quota.Release(item.Resource.UserID, item.Day, item.Resource.Size, identity)
		if err := s.confirmQuotaReleased(item); err != nil {
			failures = append(failures, err)
		}
	}
	return errors.Join(failures...)
}

func (s *CanvasImportStage) confirmQuotaReleased(item *CanvasImportStageItem) error {
	if err := s.service.confirmCanvasImportQuota(item, s.service.quota); err != nil {
		return err
	}
	canvasImportQuotaOwners.Delete(s.service.canvasImportQuotaKey(item.Resource.UserID, item.Identity))
	return nil
}

func (s *Service) confirmCanvasImportQuota(item *CanvasImportStageItem, owner Quota) error {
	reservation, err := s.repo.UploadReservation(item.Resource.UserID, item.Identity)
	if err != nil {
		return err
	}
	if reservation != nil {
		return errors.New("团队导入资源配额尚未结清")
	}
	if quota, ok := owner.(interface {
		PendingBytes(string, string) (int64, bool)
	}); ok {
		if _, pending := quota.PendingBytes(item.Resource.UserID, item.Identity); pending {
			return errors.New("团队导入资源配额尚未结清")
		}
	}
	return nil
}
