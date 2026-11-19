package asset

import (
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
	"os"
	"path"
	"path/filepath"
	"runtime"
	"strings"

	"infinite-canvas/backend/internal/assets"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

func (s *Service) RecoverCanvasImportFile(tx *gorm.DB, userID string, item CanvasImportStageItem, expected []byte, published bool) (bool, error) {
	store, ok := s.blobs.(*FileStore)
	if !ok || store == nil || !validCanvasImportID(userID) {
		return false, nil
	}
	resource := item.Resource
	extensions := map[string]string{"image/png": "png", "image/jpeg": "jpg", "image/webp": "webp", "audio/wav": "wav", "audio/x-wav": "wav", "audio/mpeg": "mp3", "video/mp4": "mp4", "video/webm": "webm"}
	ext, ok := extensions[resource.MimeType]
	identity := NormalizedUploadKey([]string{"team-canvas-import:" + resource.ID})
	digest := sha256.Sum256(expected)
	if !ok || !validCanvasImportID(resource.ID) || resource.UserID != userID || resource.Provider != "local" || NormalizeKind("", resource.MimeType) != resource.Kind || resource.Endpoint != "" || resource.Bucket != "" || resource.ObjectKey != path.Join("users", userID, "canvas-import", resource.ID+"."+ext) || identity == nil || item.Identity != *identity || resource.Size != int64(len(expected)) || len(expected) == 0 || item.ContentHash != hex.EncodeToString(digest[:]) || (item.Reserved && item.Day == "") {
		return false, nil
	}
	repo := NewRepository(repository.New(tx))
	held, err := repo.UploadReservation(userID, item.Identity)
	if err != nil {
		return false, err
	}
	if held != nil && (!item.Reserved || held.Unattributed() || held.Day != item.Day || held.Size != resource.Size) {
		return false, nil
	}
	if published {
		actual, err := repo.ResourceForUser(userID, resource.ID)
		if err != nil {
			if errors.Is(err, gorm.ErrRecordNotFound) {
				return false, nil
			}
			return false, err
		}
		return actual.Status == model.ResourceStatusReady && actual.Provider == resource.Provider && actual.Endpoint == resource.Endpoint && actual.Bucket == resource.Bucket && actual.ObjectKey == resource.ObjectKey && actual.UploadKey != nil && *actual.UploadKey == item.Identity, nil
	}
	var count int64
	if err := tx.Model(&model.Resource{}).Where("object_key = ?", resource.ObjectKey).Count(&count).Error; err != nil || count != 0 {
		return false, err
	}
	aliased, err := canvasImportHasLocalAlias(tx, store, resource.ObjectKey)
	if err != nil || aliased {
		return false, err
	}
	protected, err := repo.CanvasHistoryReferencesObject(&resource)
	if err != nil || protected {
		return false, err
	}
	snapshot, err := repo.ResourceReferenceSnapshot(userID, "", []string{resource.ID})
	if err != nil {
		return false, err
	}
	for _, reference := range snapshot.Direct {
		if reference.ResourceID == resource.ID {
			return false, nil
		}
	}
	candidates := map[string]struct{}{resource.ID: {}}
	for _, document := range snapshot.Documents {
		for index, text := range []string{document.PrimaryJSON, document.SecondaryJSON} {
			if strings.TrimSpace(text) == "" {
				continue
			}
			if len(assets.DocumentReferencedIDs(text, candidates)) != 0 {
				return false, nil
			}
			if !json.Valid([]byte(text)) {
				if index != 0 || (document.Kind != "任务结果" && document.Kind != "风格") || strings.Contains(text, resource.ID) {
					return false, nil
				}
			}
		}
	}
	owned, err := canvasImportOwnedObject(store, item, expected)
	if err != nil || !owned {
		return false, err
	}
	if err := store.Delete(resource.ObjectKey); err != nil {
		return false, err
	}
	return true, nil
}

func canvasImportHasLocalAlias(tx *gorm.DB, store *FileStore, objectKey string) (bool, error) {
	target, err := store.path(objectKey)
	if err != nil {
		return true, err
	}
	target = canonicalPath(target)
	var keys []string
	if err := tx.Model(&model.Resource{}).Where("provider IS NULL OR provider = ? OR LOWER(provider) = ?", "", "local").Pluck("object_key", &keys).Error; err != nil {
		return true, err
	}
	for _, key := range keys {
		if strings.TrimSpace(key) == "" {
			continue
		}
		candidate, err := store.path(key)
		if err != nil {
			return true, nil
		}
		if info, err := os.Lstat(candidate); err == nil && info.Mode()&os.ModeSymlink != 0 {
			if _, err := filepath.EvalSymlinks(candidate); err != nil {
				return true, nil
			}
		} else if err != nil && !errors.Is(err, os.ErrNotExist) {
			return true, err
		}
		candidate = canonicalPath(candidate)
		if candidate == target || (runtime.GOOS == "windows" && strings.EqualFold(candidate, target)) {
			return true, nil
		}
	}
	return false, nil
}

func canvasImportOwnedObject(store *FileStore, item CanvasImportStageItem, expected []byte) (bool, error) {
	target, err := store.path(item.Resource.ObjectKey)
	if err != nil {
		return false, err
	}
	info, err := os.Lstat(target)
	if errors.Is(err, os.ErrNotExist) {
		if err := store.ensureSafeParent(filepath.Dir(target)); err != nil {
			return false, err
		}
		return true, nil
	}
	if err != nil {
		return false, err
	}
	if !item.Created || item.FileIdentity == "" || !info.Mode().IsRegular() || info.Mode()&os.ModeSymlink != 0 {
		return false, nil
	}
	if err := store.ensureSafeExistingPath(target); err != nil {
		return false, err
	}
	file, err := os.Open(target)
	if err != nil {
		return false, err
	}
	opened, statErr := file.Stat()
	fileID, links, identityErr := canvasImportFileIdentity(file)
	body, readErr := io.ReadAll(io.LimitReader(file, int64(len(expected))+1))
	closeErr := file.Close()
	if statErr != nil || identityErr != nil || readErr != nil || closeErr != nil {
		return false, errors.Join(statErr, identityErr, readErr, closeErr)
	}
	if !os.SameFile(info, opened) || fileID != item.FileIdentity || links != 1 || !bytes.Equal(body, expected) {
		return false, nil
	}
	current, err := os.Lstat(target)
	if err != nil || !os.SameFile(opened, current) {
		return false, err
	}
	return true, nil
}

func (s *Service) rollbackCanvasImportFile(item CanvasImportStageItem, expected []byte) (bool, error) {
	source, ok := s.repo.(interface{ DB() *gorm.DB })
	if !ok || source.DB().Dialector.Name() != "sqlite" {
		return false, errors.New("当前数据库不支持安全清理导入暂存")
	}
	var cleaned bool
	err := source.DB().Transaction(func(tx *gorm.DB) error {
		if err := tx.Model(&model.UserUploadReservation{}).Where("user_id = ? AND identity = ?", item.Resource.UserID, item.Identity).UpdateColumn("identity", gorm.Expr("identity")).Error; err != nil {
			return err
		}
		var err error
		cleaned, err = s.RecoverCanvasImportFile(tx, item.Resource.UserID, item, expected, false)
		return err
	})
	return cleaned, err
}

func (s *Service) FinishRecoveredCanvasImportItem(item CanvasImportStageItem, published bool) error {
	held, err := s.repo.UploadReservation(item.Resource.UserID, item.Identity)
	if err != nil {
		return err
	}
	if held != nil && (!item.Reserved || held.Unattributed() || held.Day != item.Day || held.Size != item.Resource.Size) {
		return errors.New("导入资源配额身份不一致")
	}
	if published {
		actual, err := s.repo.ResourceForUser(item.Resource.UserID, item.Resource.ID)
		if err != nil || actual.Status != model.ResourceStatusReady || actual.ObjectKey != item.Resource.ObjectKey || actual.UploadKey == nil || *actual.UploadKey != item.Identity {
			return errors.New("导入资源状态尚无法确认")
		}
	} else {
		source, ok := s.repo.(interface{ DB() *gorm.DB })
		if !ok {
			return errors.New("导入资源引用尚无法确认")
		}
		var count int64
		if err := source.DB().Model(&model.Resource{}).Where("object_key = ?", item.Resource.ObjectKey).Count(&count).Error; err != nil {
			return err
		}
		if count != 0 {
			return errors.New("导入资源仍被引用")
		}
		store, ok := s.blobs.(*FileStore)
		if !ok || store == nil {
			return errors.New("导入资源存储尚无法确认")
		}
		aliased, err := canvasImportHasLocalAlias(source.DB(), store, item.Resource.ObjectKey)
		if err != nil {
			return err
		}
		if aliased {
			return errors.New("导入资源仍被引用")
		}
	}
	quota := s.quota
	key := s.canvasImportQuotaKey(item.Resource.UserID, item.Identity)
	if original, ok := canvasImportQuotaOwners.Load(key); ok {
		quota = original.(Quota)
	}
	if item.Reserved {
		if published {
			quota.Commit(item.Resource.UserID, item.Resource.Size, item.Identity)
		} else {
			quota.Release(item.Resource.UserID, item.Day, item.Resource.Size, item.Identity)
		}
	}
	if err := s.confirmCanvasImportQuota(&item, quota); err != nil {
		return err
	}
	if err := s.confirmCanvasImportQuota(&item, s.quota); err != nil {
		return err
	}
	canvasImportQuotaOwners.Delete(key)
	return nil
}
