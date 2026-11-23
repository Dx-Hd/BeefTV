package handler

import (
	"net/http"
	"strconv"
	"strings"

	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
)

func registerTeamMediaRoutes(r *gin.RouterGroup, workspace *team.CanvasWorkspace, token func(*gin.Context) string) {
	r.GET("/resources", func(c *gin.Context) {
		items, err := workspace.Media(token(c))
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, items)
	})
	r.GET("/resources/:resourceId", func(c *gin.Context) {
		item, err := workspace.MediaByID(token(c), c.Param("resourceId"))
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, item)
	})
	r.POST("/resources", func(c *gin.Context) {
		if err := workspace.CheckMediaWrite(token(c)); err != nil {
			failTeam(c, err)
			return
		}
		limit, err := workspace.MediaUploadBodyLimit()
		if err != nil {
			failService(c, err)
			return
		}
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, limit)
		file, err := c.FormFile("file")
		if c.Request.MultipartForm != nil {
			defer c.Request.MultipartForm.RemoveAll()
		}
		if err != nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		width, errWidth := optionalMediaInt(c.PostForm("width"))
		height, errHeight := optionalMediaInt(c.PostForm("height"))
		duration, errDuration := optionalMediaInt(c.PostForm("durationMs"))
		if errWidth != nil || errHeight != nil || errDuration != nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		item, err := workspace.UploadMedia(token(c), file, c.PostForm("kind"), width, height, int64(duration), c.GetHeader("X-Idempotency-Key"))
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, item)
	})
	r.GET("/resources/:resourceId/file", func(c *gin.Context) {
		stream, err := workspace.OpenMedia(token(c), c.Param("resourceId"), c.GetHeader("Range"))
		if err != nil {
			failTeam(c, err)
			return
		}
		defer stream.Body.Close()
		c.Header("X-Content-Type-Options", "nosniff")
		c.Header("Content-Security-Policy", "sandbox; default-src 'none'")
		c.Header("Accept-Ranges", stream.AcceptRanges)
		if stream.ContentRange != "" {
			c.Header("Content-Range", stream.ContentRange)
		}
		mimeType := strings.ToLower(strings.TrimSpace(stream.Resource.MimeType))
		switch mimeType {
		case "audio/wave", "audio/vnd.wave":
			mimeType = "audio/wav"
		case "image/png", "image/jpeg", "image/gif", "image/webp", "image/avif", "video/mp4", "video/webm", "video/quicktime", "audio/mpeg", "audio/mp4", "audio/ogg", "audio/wav", "audio/x-wav", "audio/aac", "audio/flac", "audio/x-flac", "audio/webm":
		default:
			mimeType = "application/octet-stream"
			c.Header("Content-Disposition", "attachment")
		}
		c.DataFromReader(stream.StatusCode, stream.ContentLength, mimeType, stream.Body, nil)
	})
}

func optionalMediaInt(value string) (int, error) {
	if strings.TrimSpace(value) == "" {
		return 0, nil
	}
	return strconv.Atoi(value)
}
