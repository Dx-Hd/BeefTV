package team

import (
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"net/http"
	"os"
	"path/filepath"

	"infinite-canvas/backend/internal/asset"
	"infinite-canvas/backend/internal/desktopstorage"
	"infinite-canvas/backend/internal/kernel"
)

func (s *CanvasWorkspace) lockCanvasImport(teamID, memberID, operationID string) (*os.File, string, error) {
	if s.db.Dialector.Name() != "sqlite" {
		return nil, "", canvasImportInvalid("当前数据库不支持安全导入锁")
	}
	var databases []struct {
		Name string `gorm:"column:name"`
		File string `gorm:"column:file"`
	}
	if err := s.db.Raw("PRAGMA database_list").Scan(&databases).Error; err != nil {
		return nil, "", err
	}
	var dbPath string
	for _, entry := range databases {
		if entry.Name == "main" {
			dbPath = entry.File
			break
		}
	}
	if dbPath == "" {
		return nil, "", canvasImportInvalid("当前数据库不支持安全导入锁")
	}
	resolved, err := filepath.EvalSymlinks(dbPath)
	if err != nil {
		return nil, "", err
	}
	dir := filepath.Join(filepath.Dir(resolved), "."+filepath.Base(resolved)+".canvas-import-locks")
	if err := os.Mkdir(dir, 0o700); err != nil && !errors.Is(err, os.ErrExist) {
		return nil, "", err
	}
	info, err := os.Lstat(dir)
	if err != nil || !info.IsDir() || info.Mode()&os.ModeSymlink != 0 {
		return nil, "", canvasImportInvalid("导入锁目录无效")
	}
	digest := sha256.Sum256([]byte(teamID + "\x00" + memberID + "\x00" + operationID))
	path := filepath.Join(dir, hex.EncodeToString(digest[:])+".lock")
	if existing, err := os.Lstat(path); err == nil {
		if !existing.Mode().IsRegular() || existing.Mode()&os.ModeSymlink != 0 {
			return nil, "", canvasImportInvalid("导入锁文件无效")
		}
	} else if !errors.Is(err, os.ErrNotExist) {
		return nil, "", err
	}
	file, err := desktopstorage.LockFile(path)
	if err != nil {
		return nil, "", kernel.NewAppError(http.StatusConflict, "原导入正在进行，请稍后核对")
	}
	opened, openErr := file.Stat()
	current, statErr := os.Lstat(path)
	if openErr != nil || statErr != nil || !current.Mode().IsRegular() || current.Mode()&os.ModeSymlink != 0 || !os.SameFile(opened, current) {
		_ = file.Close()
		return nil, "", canvasImportInvalid("导入锁文件身份已变化")
	}
	identity, err := asset.CanvasImportLockIdentity(file)
	if err != nil {
		_ = file.Close()
		return nil, "", err
	}
	return file, identity, nil
}
