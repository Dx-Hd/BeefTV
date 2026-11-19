package handler

import (
	"context"
	"errors"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"time"

	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/referencestorage"

	"github.com/gin-gonic/gin"
)

// referenceStorageWorkspace is the whole capability these routes need. Hosted
// workspaces serve reference media themselves, so the settings stay local-only.
type referenceStorageWorkspace interface {
	IsLocalMode() bool
	DataDir() string
}

// RegisterReferenceStorageRoutes is the browser counterpart of the Wails
// reference-storage binding. SecretAccessKey is accepted on write and never
// returned; reads project referencestorage.PublicConfig.
func RegisterReferenceStorageRoutes(r *gin.RouterGroup, svc referenceStorageWorkspace) {
	r.GET("/settings/reference-storage", func(c *gin.Context) {
		dir, err := referenceStorageDir(c, svc)
		if err != nil {
			fail(c, http.StatusUnauthorized, err)
			return
		}
		config, err := referencestorage.Load(dir)
		if err != nil {
			failService(c, kernel.WrapAppError(http.StatusBadRequest, "已有对象存储配置无法读取，请重新填写完整配置与 Secret Key 后保存覆盖", err))
			return
		}
		ok(c, config.Public())
	})
	r.PUT("/settings/reference-storage", func(c *gin.Context) {
		dir, err := referenceStorageDir(c, svc)
		if err != nil {
			fail(c, http.StatusUnauthorized, err)
			return
		}
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 64<<10)
		var config referencestorage.Config
		if err := c.ShouldBindJSON(&config); err != nil {
			failService(c, kernel.BadAuthRequest("对象存储配置格式无效"))
			return
		}
		public, err := referencestorage.Save(dir, config)
		if err != nil {
			failService(c, referenceStorageFailure(err))
			return
		}
		ok(c, public)
	})
	r.POST("/settings/reference-storage/test", func(c *gin.Context) {
		dir, err := referenceStorageDir(c, svc)
		if err != nil {
			fail(c, http.StatusUnauthorized, err)
			return
		}
		config, err := referencestorage.Load(dir)
		if err != nil {
			failService(c, kernel.WrapAppError(http.StatusBadRequest, "已有对象存储配置无法读取，请重新填写完整配置与 Secret Key 后保存", err))
			return
		}
		temp := filepath.Join(dir, "cache", "tmp")
		if err := os.MkdirAll(temp, 0o700); err != nil {
			failService(c, kernel.BadAuthRequest("无法创建存储测试文件，请检查本地磁盘"))
			return
		}
		ctx, cancel := context.WithTimeout(c.Request.Context(), time.Minute)
		defer cancel()
		if err := referencestorage.Check(ctx, config, temp); err != nil {
			failService(c, referenceStorageFailure(err))
			return
		}
		ok(c, gin.H{"tested": true})
	})
}

func referenceStorageDir(c *gin.Context, svc referenceStorageWorkspace) (string, error) {
	if svc == nil || !svc.IsLocalMode() {
		return "", errors.New("参考素材对象存储仅在本地工作区可用")
	}
	if _, err := CurrentWorkspace(c); err != nil {
		return "", err
	}
	// Generation reads the same file through Service.dataDir; the workspace
	// context must never redirect these writes to another directory.
	dir := strings.TrimSpace(svc.DataDir())
	if dir == "" {
		return "", errors.New("本地工作区未初始化")
	}
	return dir, nil
}

// referenceStorageFailure keeps the domain's authored validation copy while
// filesystem failures stay out of the response body.
func referenceStorageFailure(err error) *kernel.AppError {
	var pathErr *os.PathError
	if errors.As(err, &pathErr) {
		return kernel.WrapAppError(http.StatusInternalServerError, "对象存储配置写入失败，请检查本地磁盘", err)
	}
	return kernel.WrapAppError(http.StatusBadRequest, err.Error(), err)
}
