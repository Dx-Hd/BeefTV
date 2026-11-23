package handler

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/database"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/repository"
	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
)

func TestTeamCanvasImportVideoBrowser(t *testing.T) {
	runTeamCanvasImportMediaBrowser(t, false)
}

func TestTeamCanvasImportGroupsBrowser(t *testing.T) {
	runTeamCanvasImportMediaBrowser(t, true)
}

func runTeamCanvasImportMediaBrowser(t *testing.T, groupsOnly bool) {
	t.Helper()
	dist, ffmpeg, ffprobe := os.Getenv("TEAM_CANVAS_IMPORT_VIDEO_DIST"), os.Getenv("BEEFTV_IMPORT_SYNTHETIC_FFMPEG"), os.Getenv("BEEFTV_IMPORT_SYNTHETIC_FFPROBE")
	if dist == "" || (!groupsOnly && (ffmpeg == "" || ffprobe == "")) {
		t.Skip("isolated browser assets and synthetic media tools not configured")
	}
	if !groupsOnly {
		t.Setenv("CANVAS_FFMPEG_PATH", ffmpeg)
		t.Setenv("CANVAS_FFPROBE_PATH", ffprobe)
	}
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
	group, err := members.Create("owner", "browser-fixture")
	if err != nil {
		t.Fatal(err)
	}
	_, invitation, err := members.Invite(group.ID, team.Principal{WorkspaceID: "owner"}, team.RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	member, token, err := members.Join(invitation, "editor", "editor", "a-secure-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	service := app.NewLocal(repository.New(db), dir)
	t.Cleanup(func() { _ = service.Close() })
	workspace := team.NewCanvasWorkspace(db, service.CanvasService(), service.ResourceService(), service)
	archives := map[string][]byte{}
	if !groupsOnly {
		for _, item := range []struct{ name, codec, audioCodec, mime string }{{"mp4", "libx264", "aac", "video/mp4"}, {"webm", "libvpx-vp9", "libopus", "video/webm"}} {
			path := filepath.Join(dir, "fixture."+item.name)
			cmd := exec.Command(ffmpeg, "-v", "error", "-f", "lavfi", "-i", "testsrc2=size=64x64:rate=5:duration=1", "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000:duration=1", "-c:v", item.codec, "-c:a", item.audioCodec, "-pix_fmt", "yuv420p", "-shortest", path)
			if output, err := cmd.CombinedOutput(); err != nil {
				t.Fatalf("generate: %v: %s", err, output)
			}
			data, err := os.ReadFile(path)
			if err != nil {
				t.Fatal(err)
			}
			archives[item.name] = teamVideoImportFixture(t, item.mime, data)
		}
		archives["personal-media"], _ = personalMediaArchive(t, false)
	}
	archives["groups"] = nestedPersonalGroupImportFixture(t)
	html, err := os.ReadFile(filepath.Join(dist, "test", "fixtures", "team-canvas-import-video-browser-harness.html"))
	if err != nil {
		t.Fatal(err)
	}
	fixture, _ := json.Marshal(map[string]any{"token": token, "teamId": member.TeamID, "memberId": member.ID, "role": member.Role})
	html = bytes.Replace(html, []byte("</head>"), []byte(fmt.Sprintf("<script>window.importFixture=%s</script></head>", fixture)), 1)
	router := gin.New()
	router.GET("/fixture", func(c *gin.Context) { c.Data(http.StatusOK, "text/html; charset=utf-8", html) })
	router.GET("/fixture.zip", func(c *gin.Context) {
		data, ok := archives[c.Query("format")]
		if !ok {
			c.Status(http.StatusNotFound)
			return
		}
		c.Data(http.StatusOK, "application/zip", data)
	})
	mux := http.NewServeMux()
	mux.Handle("/api/team/", TeamMemberHandler(members, points.New(db), workspace, nil, nil, "owner"))
	mux.Handle("/fixture", router)
	mux.Handle("/fixture.zip", router)
	mux.Handle("/", http.FileServer(http.Dir(dist)))
	server := httptest.NewServer(mux)
	defer server.Close()
	_, source, _, _ := runtime.Caller(0)
	driver, err := filepath.Abs(filepath.Join(filepath.Dir(source), "../../../web/test/fixtures/team-canvas-import-video-browser-driver.mjs"))
	if err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 90*time.Second)
	defer cancel()
	command := exec.CommandContext(ctx, "node", driver, server.URL)
	command.Env = append(os.Environ(), "TEAM_CANVAS_GROUPS_ONLY=0")
	expected := "team video archive browser passed"
	if groupsOnly {
		command.Env = append(command.Env, "TEAM_CANVAS_GROUPS_ONLY=1")
		expected = "team groups archive browser passed"
	}
	output, err := command.CombinedOutput()
	if err != nil || !strings.Contains(string(output), expected) {
		t.Fatalf("browser: %v\n%s", err, output)
	}
	var canvases, assets, resources int64
	db.Model(&model.CanvasProject{}).Where("user_id = ?", group.ID).Count(&canvases)
	db.Model(&model.Asset{}).Where("user_id = ?", group.ID).Count(&assets)
	db.Model(&model.Resource{}).Where("user_id = ?", group.ID).Count(&resources)
	if groupsOnly && (canvases != 1 || assets != 0 || resources != 0) || !groupsOnly && (canvases != 7 || assets != 10 || resources != 10) {
		t.Fatalf("duplicate or missing rows: %d %d %d", canvases, assets, resources)
	}
	if !groupsOnly {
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
		if files != int(resources) {
			t.Fatalf("rejected import left resource files: got %d, expected %d", files, resources)
		}
	}
}
