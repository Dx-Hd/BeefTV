package handler

import (
	"archive/zip"
	"bytes"
	"encoding/json"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/database"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"
	"infinite-canvas/backend/internal/team"

	"gorm.io/gorm"
)

func teamVideoImportFixture(t *testing.T, mime string, data []byte) []byte {
	t.Helper()
	manifest := fmt.Sprintf(`{"app":"infinite-canvas","version":4,"exportedAt":"fixture","projects":[{"project":{"id":"old-canvas","title":"personal video","nodes":[{"id":"v","type":"video","position":{"x":42,"y":21},"width":100,"height":100,"metadata":{"storageKey":"video:old","content":"blob:expired","durationMs":999999,"naturalWidth":999}}],"connections":[]},"files":[{"storageKey":"video:old","path":"projects/video.bin","mimeType":%q,"bytes":%d}]}]}`, mime, len(data))
	var out bytes.Buffer
	writer := zip.NewWriter(&out)
	for _, entry := range []struct {
		name string
		data []byte
	}{{"projects.json", []byte(manifest)}, {"projects/video.bin", data}} {
		w, err := writer.Create(entry.name)
		if err != nil {
			t.Fatal(err)
		}
		if _, err := w.Write(entry.data); err != nil {
			t.Fatal(err)
		}
	}
	if err := writer.Close(); err != nil {
		t.Fatal(err)
	}
	return out.Bytes()
}

func TestTeamCanvasImportVideoSQLite(t *testing.T) {
	ffmpeg, ffprobe := os.Getenv("BEEFTV_IMPORT_SYNTHETIC_FFMPEG"), os.Getenv("BEEFTV_IMPORT_SYNTHETIC_FFPROBE")
	if ffmpeg == "" || ffprobe == "" {
		t.Skip("synthetic media tools not configured")
	}
	t.Setenv("CANVAS_FFMPEG_PATH", ffmpeg)
	t.Setenv("CANVAS_FFPROBE_PATH", ffprobe)
	dir := t.TempDir()
	db, err := database.Open(database.Config{Driver: "sqlite", DSN: filepath.Join(dir, "team.db")})
	if err != nil {
		t.Fatal(err)
	}
	if err := database.ConfigurePool(db); err != nil {
		t.Fatal(err)
	}
	conn, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = conn.Close() })
	if err := database.MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&model.Workspace{ID: "owner", Name: "owner"}).Error; err != nil {
		t.Fatal(err)
	}
	members := team.New(db)
	owner := team.Principal{WorkspaceID: "owner"}
	first, err := members.Create("owner", "first")
	if err != nil {
		t.Fatal(err)
	}
	second, err := members.Create("owner", "second")
	if err != nil {
		t.Fatal(err)
	}
	join := func(teamID, name, role string) string {
		t.Helper()
		_, invitation, err := members.Invite(teamID, owner, role, time.Now().Add(time.Hour))
		if err != nil {
			t.Fatal(err)
		}
		_, token, err := members.Join(invitation, name, name, "a-secure-passphrase")
		if err != nil {
			t.Fatal(err)
		}
		return token
	}
	editor := join(first.ID, "editor", team.RoleEditor)
	viewer := join(first.ID, "viewer", team.RoleViewer)
	outsider := join(second.ID, "outsider", team.RoleEditor)
	service := app.NewLocal(repository.New(db), dir)
	t.Cleanup(func() { _ = service.Close() })
	workspace := team.NewCanvasWorkspace(db, service.CanvasService(), service.ResourceService(), service)
	var rollbackArchive []byte
	for _, fixture := range []struct{ name, codec, mime string }{{"sample.mp4", "libx264", "video/mp4"}, {"sample.webm", "libvpx-vp9", "video/webm"}} {
		t.Run(fixture.name, func(t *testing.T) {
			file := filepath.Join(t.TempDir(), fixture.name)
			cmd := exec.Command(ffmpeg, "-v", "error", "-f", "lavfi", "-i", "testsrc2=size=64x64:rate=5:duration=1", "-c:v", fixture.codec, "-pix_fmt", "yuv420p", file)
			if output, err := cmd.CombinedOutput(); err != nil {
				t.Fatalf("generate: %v: %s", err, output)
			}
			data, err := os.ReadFile(file)
			if err != nil {
				t.Fatal(err)
			}
			archive := teamVideoImportFixture(t, fixture.mime, data)
			rollbackArchive = archive
			if _, err := workspace.ImportCanvasArchive(viewer, "viewer-"+fixture.name, archive); err == nil {
				t.Fatal("viewer imported video")
			}
			for _, bad := range [][]byte{data[:len(data)-1], []byte("forged video")} {
				if _, err := workspace.ImportCanvasArchive(editor, "invalid-"+fixture.name, teamVideoImportFixture(t, fixture.mime, bad)); err == nil {
					t.Fatal("invalid video accepted")
				}
			}
			result, err := workspace.ImportCanvasArchive(editor, "success-"+fixture.name, archive)
			if err != nil {
				t.Fatal(err)
			}
			if result.Status != "committed" || len(result.ProjectIDs) != 1 || len(result.ResourceIDs) != 1 {
				t.Fatalf("result=%+v", result)
			}
			canvas, err := workspace.Canvas(editor, result.ProjectIDs[0])
			if err != nil {
				t.Fatal(err)
			}
			var document struct {
				Nodes []struct {
					Metadata map[string]any `json:"metadata"`
				} `json:"nodes"`
			}
			if err := json.Unmarshal(canvas, &document); err != nil {
				t.Fatal(err)
			}
			meta := document.Nodes[0].Metadata
			if meta["storageKey"] != "resource:"+result.ResourceIDs[0] || meta["content"] != "/api/team/resources/"+result.ResourceIDs[0]+"/file" || meta["durationMs"] != float64(1000) || meta["naturalWidth"] != float64(64) {
				t.Fatalf("metadata=%v", meta)
			}
			stream, err := workspace.OpenMedia(editor, result.ResourceIDs[0], "")
			if err != nil {
				t.Fatal(err)
			}
			actual, readErr := io.ReadAll(stream.Body)
			_ = stream.Body.Close()
			if readErr != nil || !bytes.Equal(actual, data) {
				t.Fatal("stored video differs")
			}
			if stream, err := workspace.OpenMedia(outsider, result.ResourceIDs[0], ""); err == nil {
				_ = stream.Body.Close()
				t.Fatal("other team read video")
			}
			replay, err := workspace.ImportCanvasArchive(editor, "success-"+fixture.name, archive)
			if err != nil || strings.Join(replay.ProjectIDs, ",") != strings.Join(result.ProjectIDs, ",") || strings.Join(replay.ResourceIDs, ",") != strings.Join(result.ResourceIDs, ",") {
				t.Fatalf("replay=%+v err=%v", replay, err)
			}
			if _, err := workspace.ImportCanvasArchive(editor, "success-"+fixture.name, append(append([]byte(nil), archive...), 0)); err == nil {
				t.Fatal("operation reused for different bytes")
			}
		})
	}
	var canvasCount, resourceCount int64
	db.Model(&model.CanvasProject{}).Where("user_id = ?", first.ID).Count(&canvasCount)
	db.Model(&model.Resource{}).Where("user_id = ?", first.ID).Count(&resourceCount)
	if canvasCount != 2 || resourceCount != 2 {
		t.Fatalf("counts: %d canvases, %d resources", canvasCount, resourceCount)
	}
	if err := db.Callback().Create().Before("gorm:create").Register("fixture-video-failure", func(tx *gorm.DB) {
		if tx.Statement.Table == "canvas_projects" {
			tx.AddError(io.ErrUnexpectedEOF)
		}
	}); err != nil {
		t.Fatal(err)
	}
	if _, err := workspace.ImportCanvasArchive(editor, "rollback-video", rollbackArchive); err == nil {
		t.Fatal("injected failure succeeded")
	}
	if err := db.Callback().Create().Remove("fixture-video-failure"); err != nil {
		t.Fatal(err)
	}
	db.Model(&model.CanvasProject{}).Where("user_id = ?", first.ID).Count(&canvasCount)
	db.Model(&model.Resource{}).Where("user_id = ?", first.ID).Count(&resourceCount)
	if canvasCount != 2 || resourceCount != 2 {
		t.Fatalf("failed import left rows: %d canvases, %d resources", canvasCount, resourceCount)
	}
	files := 0
	if err := filepath.WalkDir(filepath.Join(dir, "resources"), func(_ string, entry os.DirEntry, err error) error {
		if err != nil {
			return err
		}
		if !entry.IsDir() {
			files++
		}
		return nil
	}); err != nil {
		t.Fatal(err)
	}
	if files != 2 {
		t.Fatalf("failed import left files: %d", files)
	}
	if result, err := workspace.ImportCanvasArchive(editor, "rollback-video", rollbackArchive); err != nil || result.Status != "committed" {
		t.Fatalf("retry=%+v err=%v", result, err)
	}
}
