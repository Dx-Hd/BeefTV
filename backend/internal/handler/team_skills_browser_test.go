package handler

import (
	"archive/zip"
	"bytes"
	"context"
	"encoding/json"
	"io"
	"mime/multipart"
	"net"
	"net/http"
	"net/http/httptest"
	"net/url"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/database"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/repository"
	"infinite-canvas/backend/internal/skills"
	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
)

func TestTeamStoryboardSkillsBrowserWithSyntheticDatabase(t *testing.T) {
	gin.SetMode(gin.TestMode)
	frontend := os.Getenv("TEAM_UNIFIED_FIXTURE_URL")
	if frontend == "" {
		t.Skip("isolated frontend fixture not configured")
	}
	u, err := url.Parse(frontend)
	if err != nil || u.Scheme != "http" || net.ParseIP(u.Hostname()) == nil || !net.ParseIP(u.Hostname()).IsLoopback() {
		t.Fatal("frontend fixture must be loopback")
	}
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
	var calls, imageCalls atomic.Int32
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if strings.HasSuffix(r.URL.Path, "/images/generations") {
			imageCalls.Add(1)
			var body struct {
				Prompt string `json:"prompt"`
			}
			if json.NewDecoder(r.Body).Decode(&body) != nil || !strings.Contains(body.Prompt, "浏览器合成技能正文") || !strings.Contains(body.Prompt, "浏览器合成参考文件") || strings.Contains(body.Prompt, "BROWSER_SCRIPT_MUST_NOT_LOAD") {
				t.Error("fake image model did not receive the allowed skill text")
			}
			w.Header().Set("Content-Type", "application/json")
			_, _ = w.Write([]byte(`{"data":[{"b64_json":"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/a90AAAAASUVORK5CYII="}]}`))
			return
		}
		calls.Add(1)
		var body struct {
			Messages []struct {
				Content string `json:"content"`
			} `json:"messages"`
		}
		if err := json.NewDecoder(r.Body).Decode(&body); err != nil || len(body.Messages) != 1 || !strings.Contains(body.Messages[0].Content, "浏览器合成技能正文") || !strings.Contains(body.Messages[0].Content, "浏览器合成参考文件") || strings.Contains(body.Messages[0].Content, "BROWSER_SCRIPT_MUST_NOT_LOAD") {
			t.Errorf("fake model did not receive the allowed team skill text")
		}
		w.Header().Set("Content-Type", "application/json")
		_ = json.NewEncoder(w).Encode(map[string]any{"choices": []any{map[string]any{"message": map[string]any{"content": `{"title":"合成","rows":[{"durationSeconds":5,"plotDescription":"临时技能镜头"}]}`}}}})
	}))
	t.Cleanup(upstream.Close)
	db, err := database.Open(database.Config{Driver: "sqlite", DSN: filepath.Join(t.TempDir(), "browser-skills.sqlite")})
	if err != nil {
		t.Fatal(err)
	}
	if err := database.ConfigurePool(db); err != nil {
		t.Fatal(err)
	}
	connection, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = connection.Close() })
	if err := database.MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&model.Workspace{ID: "owner", Name: "fixture"}).Error; err != nil {
		t.Fatal(err)
	}
	members := team.New(db)
	group, err := members.Create("owner", "临时团队")
	if err != nil {
		t.Fatal(err)
	}
	owner := team.Principal{WorkspaceID: "owner"}
	join := func(login, role string) (model.TeamMember, string) {
		t.Helper()
		_, invite, err := members.Invite(group.ID, owner, role, time.Now().Add(time.Hour))
		if err != nil {
			t.Fatal(err)
		}
		member, token, err := members.Join(invite, login, login, "fixture-password")
		if err != nil {
			t.Fatal(err)
		}
		return member, token
	}
	editor, token := join("fixture-editor", team.RoleEditor)
	_, _ = join("fixture-other", team.RoleEditor)
	_, adminToken := join("fixture-admin", team.RoleAdmin)
	local := app.NewLocal(repository.New(db), t.TempDir())
	t.Cleanup(func() { _ = local.Close() })
	config, _ := json.Marshal(map[string]any{"textModel": "fixture::model", "imageModel": "fixture::image", "channels": []any{map[string]any{"id": "fixture", "enabled": true, "baseUrl": upstream.URL + "/v1", "apiKey": "fixture-key", "apiFormat": "openai", "models": []string{"model", "image"}, "modelProfiles": []any{map[string]any{"model": "model", "capability": "text", "protocol": "chat-completion"}, map[string]any{"model": "image", "capability": "image", "protocol": "openai-image"}}}}})
	if err := local.SaveLocalModelConfig(config); err != nil {
		t.Fatal(err)
	}
	var archive bytes.Buffer
	zw := zip.NewWriter(&archive)
	for name, content := range map[string]string{"SKILL.md": "# 浏览器合成技能正文\n必须先读取 references/story.md\n读取 scripts/test.py", "references/story.md": "浏览器合成参考文件", "scripts/test.py": "BROWSER_SCRIPT_MUST_NOT_LOAD"} {
		file, err := zw.Create(name)
		if err != nil {
			t.Fatal(err)
		}
		if _, err := io.WriteString(file, content); err != nil {
			t.Fatal(err)
		}
	}
	if err := zw.Close(); err != nil {
		t.Fatal(err)
	}
	var upload bytes.Buffer
	form := multipart.NewWriter(&upload)
	file, err := form.CreateFormFile("file", "fixture.zip")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := file.Write(archive.Bytes()); err != nil {
		t.Fatal(err)
	}
	if err := form.Close(); err != nil {
		t.Fatal(err)
	}
	request := httptest.NewRequest(http.MethodPost, "/fixture", &upload)
	request.Header.Set("Content-Type", form.FormDataContentType())
	if err := request.ParseMultipartForm(20 << 20); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = request.MultipartForm.RemoveAll() })
	installed, err := local.SkillsDomain().InstallSkillUpload(group.ID, "zip", request.MultipartForm.File["file"][0], skills.SkillInstallRequest{Name: "合成分镜技能", IsPrivate: true})
	if err != nil {
		t.Fatal(err)
	}
	workspace := team.NewCanvasWorkspace(db, local.CanvasService(), local.ResourceService(), local)
	prompt := "合成剧情 @[skill:" + installed.SkillID + "]"
	document, _ := json.Marshal(map[string]any{"id": "canvas", "revision": 0, "title": "临时技能分镜画布", "nodes": []any{map[string]any{"id": "script", "type": "script", "title": "分镜脚本", "position": map[string]any{"x": 80, "y": 60}, "width": 1000, "height": 620, "metadata": map[string]any{"model": "fixture::model", "prompt": prompt, "composerContent": prompt, "storyboardShotCount": "1", "storyboardShotDuration": "5", "storyboard": map[string]any{"rows": []any{}, "visibleColumns": []string{"shotNumber", "durationSeconds", "plotDescription"}, "referenceNodeIds": []any{}}}}, map[string]any{"id": "style", "type": "text", "title": "项目画风", "position": map[string]any{"x": 1200, "y": 60}, "width": 300, "height": 240, "metadata": map[string]any{"workflowKind": "styleboard", "stylePresetId": "animation", "content": "合成动画风格"}}}, "connections": []any{}})
	if _, err := workspace.CreateCanvas(token, document); err != nil {
		t.Fatal(err)
	}
	mediaPrompt := "合成红伞 @[skill:" + installed.SkillID + "]"
	mediaDocument, _ := json.Marshal(map[string]any{"id": "media-canvas", "revision": 0, "title": "临时技能图片画布", "nodes": []any{map[string]any{"id": "image", "type": "image", "title": "图片生成", "position": map[string]any{"x": 80, "y": 80}, "width": 300, "height": 240, "metadata": map[string]any{"model": "fixture::image", "prompt": mediaPrompt, "composerContent": mediaPrompt, "size": "1024x1024", "quality": "standard", "count": 1}}}, "connections": []any{}})
	if _, err := workspace.CreateCanvas(token, mediaDocument); err != nil {
		t.Fatal(err)
	}
	rates := points.New(db)
	if _, err := rates.SaveTextRates(0, []points.TextRate{{ModelKey: "fixture::model", PointsPerCall: 7, MaxOutputTokens: 100}}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, err := rates.SaveImageRates(0, []points.ImageRate{{ModelKey: "fixture::image", Size: "1024x1024", Quality: "standard", PointsPerImage: 8}}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, _, err := members.GrantPoints(group.ID, owner, "fund", 20, ""); err != nil {
		t.Fatal(err)
	}
	media := team.NewGeneration(db, local, local.TaskService())
	generator := media.WithTextBinder(local.TeamTextDomainBinder())
	local.SetStoryboardSkillSendPort(generator)
	local.SetTeamMediaSkillSendPort(media)
	if _, err := generator.GrantTeamSkill(adminToken, team.TeamSkillMutation{MemberID: editor.ID, SkillID: installed.SkillID, VersionID: installed.VersionID, ContentHash: installed.ContentHash}); err != nil {
		t.Fatal(err)
	}
	router := TeamMemberHandler(members, rates, workspace, media, generator, "owner")
	server := httptest.NewServer(router)
	t.Cleanup(server.Close)
	local.StartWorker()
	t.Cleanup(func() {
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		_ = local.StopWorker(ctx)
	})
	web, err := filepath.Abs(filepath.Join("..", "..", "..", "web"))
	if err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 300*time.Second)
	defer cancel()
	for _, script := range []string{"test/team-canvas-media-skills.browser.test.mjs", "test/team-canvas-storyboard-skills.browser.test.mjs"} {
		command := exec.CommandContext(ctx, "node", "--test", script)
		command.Dir = web
		command.Env = append(os.Environ(), "TEAM_UNIFIED_FIXTURE_URL="+frontend, "STORYBOARD_SYNTHETIC_BACKEND="+server.URL, "STORYBOARD_SYNTHETIC_TEAM="+group.ID, "STORYBOARD_SYNTHETIC_SKILL="+installed.SkillID)
		output, err := command.CombinedOutput()
		if err != nil {
			t.Fatalf("isolated browser %s: %v\n%s", script, err, output)
		}
	}
	deadline := time.Now().Add(15 * time.Second)
	for imageCalls.Load() == 0 && time.Now().Before(deadline) {
		time.Sleep(25 * time.Millisecond)
	}
	if calls.Load() != 1 || imageCalls.Load() != 1 {
		t.Fatalf("fake upstream text=%d image=%d", calls.Load(), imageCalls.Load())
	}
	account, err := members.PointAccount(group.ID, owner)
	if err != nil || account.Account.Balance != 5 {
		t.Fatalf("balance=%d err=%v", account.Account.Balance, err)
	}
}
