package bootstrap

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/base64"
	"encoding/binary"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/database"
	"infinite-canvas/backend/internal/handler"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/referencestorage"
	"infinite-canvas/backend/internal/repository"
	"infinite-canvas/backend/internal/team"
)

func TestTeamWebHandlerOnlyServesMemberEntryAndStaticAssets(t *testing.T) {
	root := t.TempDir()
	if err := os.Mkdir(filepath.Join(root, "static"), 0700); err != nil {
		t.Fatal(err)
	}
	for name, content := range map[string]string{"team.html": "member page", "static/app.js": "member code", "secret.txt": "private"} {
		if err := os.WriteFile(filepath.Join(root, name), []byte(content), 0600); err != nil {
			t.Fatal(err)
		}
	}
	api := http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path == "/api/team/me" {
			_, _ = w.Write([]byte("member api"))
			return
		}
		http.NotFound(w, r)
	})
	site, err := handler.NewTeamWebHandler(api, root)
	if err != nil {
		t.Fatal(err)
	}
	for _, item := range []struct {
		path     string
		status   int
		contains string
	}{
		{"/", http.StatusTemporaryRedirect, ""}, {"/team", http.StatusOK, "member page"}, {"/team.html", http.StatusOK, "member page"}, {"/static/app.js", http.StatusOK, "member code"}, {"/static/", http.StatusNotFound, ""}, {"/secret.txt", http.StatusNotFound, ""}, {"/api/team/me", http.StatusOK, "member api"}, {"/api/settings/point-rates", http.StatusNotFound, ""},
	} {
		response := httptest.NewRecorder()
		site.ServeHTTP(response, httptest.NewRequest(http.MethodGet, item.path, nil))
		if response.Code != item.status || (item.contains != "" && !strings.Contains(response.Body.String(), item.contains)) {
			t.Fatalf("%s: %d %s", item.path, response.Code, response.Body.String())
		}
		if !strings.Contains(response.Header().Get("Content-Security-Policy"), "frame-ancestors 'none'") {
			t.Fatalf("missing security header for %s", item.path)
		}
	}
	frame := httptest.NewRecorder()
	site.ServeHTTP(frame, httptest.NewRequest(http.MethodGet, "/team.html?editor=1", nil))
	if frame.Code != http.StatusOK || !strings.Contains(frame.Header().Get("Content-Security-Policy"), "frame-ancestors 'self'") {
		t.Fatalf("team editor frame: status %d, CSP %q", frame.Code, frame.Header().Get("Content-Security-Policy"))
	}
}

func TestTeamBrowserVideoDelivery(t *testing.T) {
	vite, webDir := os.Getenv("TEAM_BROWSER_VITE_URL"), os.Getenv("TEAM_BROWSER_WEB_DIR")
	if vite == "" && webDir == "" {
		t.Skip("set TEAM_BROWSER_VITE_URL or TEAM_BROWSER_WEB_DIR to run the isolated browser integration")
	}
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
	video, err := os.ReadFile(filepath.Join("..", "app", "testdata", "reference-fragmented-30fps.mp4"))
	if err != nil {
		t.Fatal(err)
	}
	wav := make([]byte, 44+16000)
	copy(wav, "RIFF")
	binary.LittleEndian.PutUint32(wav[4:], uint32(len(wav)-8))
	copy(wav[8:], "WAVEfmt ")
	binary.LittleEndian.PutUint32(wav[16:], 16)
	binary.LittleEndian.PutUint16(wav[20:], 1)
	binary.LittleEndian.PutUint16(wav[22:], 1)
	binary.LittleEndian.PutUint32(wav[24:], 8000)
	binary.LittleEndian.PutUint32(wav[28:], 16000)
	binary.LittleEndian.PutUint16(wav[32:], 2)
	binary.LittleEndian.PutUint16(wav[34:], 16)
	copy(wav[36:], "data")
	binary.LittleEndian.PutUint32(wav[40:], 16000)
	var upstream *httptest.Server
	var filesMu sync.Mutex
	files := map[string][]byte{}
	requests := make(chan map[string]any, 3)
	imageRequests := make(chan map[string]any, 1)
	audioRequests := make(chan map[string]any, 1)
	upstream = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch {
		case r.Method == http.MethodPut && strings.HasPrefix(r.URL.Path, "/fixture/beeftv/references/"):
			body, err := io.ReadAll(r.Body)
			if err != nil {
				w.WriteHeader(http.StatusBadRequest)
				return
			}
			filesMu.Lock()
			files[strings.TrimPrefix(r.URL.Path, "/fixture")] = body
			filesMu.Unlock()
		case r.Method == http.MethodGet && strings.HasPrefix(r.URL.Path, "/beeftv/references/"):
			filesMu.Lock()
			body, ok := files[r.URL.Path]
			filesMu.Unlock()
			if !ok {
				http.NotFound(w, r)
				return
			}
			_, _ = w.Write(body)
		case r.Method == http.MethodPost && r.URL.Path == "/v1/video/generations":
			var request map[string]any
			if err := json.NewDecoder(r.Body).Decode(&request); err != nil {
				w.WriteHeader(http.StatusBadRequest)
				return
			}
			select {
			case requests <- request:
			default:
				w.WriteHeader(http.StatusTooManyRequests)
				return
			}
			w.Header().Set("Content-Type", "application/json")
			_ = json.NewEncoder(w).Encode(map[string]any{"id": "fixture-video", "status": "completed", "video_url": upstream.URL + "/video.mp4"})
		case r.Method == http.MethodPost && r.URL.Path == "/v1/images/edits":
			if err := r.ParseMultipartForm(1 << 20); err != nil {
				w.WriteHeader(http.StatusBadRequest)
				return
			}
			images := []string{}
			for _, header := range r.MultipartForm.File["image"] {
				file, err := header.Open()
				if err != nil {
					w.WriteHeader(http.StatusBadRequest)
					return
				}
				image, err := io.ReadAll(file)
				_ = file.Close()
				if err != nil {
					w.WriteHeader(http.StatusBadRequest)
					return
				}
				images = append(images, base64.StdEncoding.EncodeToString(image))
			}
			select {
			case imageRequests <- map[string]any{"model": r.FormValue("model"), "size": r.FormValue("size"), "quality": r.FormValue("quality"), "n": r.FormValue("n"), "images": images}:
			default:
				w.WriteHeader(http.StatusTooManyRequests)
				return
			}
			w.Header().Set("Content-Type", "application/json")
			_, _ = w.Write([]byte(`{"data":[{"b64_json":"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/a90AAAAASUVORK5CYII="}]}`))
		case r.Method == http.MethodPost && r.URL.Path == "/v1/images/generations":
			var request map[string]any
			if err := json.NewDecoder(r.Body).Decode(&request); err != nil {
				w.WriteHeader(http.StatusBadRequest)
				return
			}
			select {
			case imageRequests <- request:
			default:
				w.WriteHeader(http.StatusTooManyRequests)
				return
			}
			w.Header().Set("Content-Type", "application/json")
			_, _ = w.Write([]byte(`{"data":[{"b64_json":"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/a90AAAAASUVORK5CYII="}]}`))
		case r.Method == http.MethodPost && r.URL.Path == "/v1/audio/speech":
			var request map[string]any
			if err := json.NewDecoder(r.Body).Decode(&request); err != nil {
				w.WriteHeader(http.StatusBadRequest)
				return
			}
			select {
			case audioRequests <- request:
			default:
				w.WriteHeader(http.StatusTooManyRequests)
				return
			}
			w.Header().Set("Content-Type", "audio/wav")
			_, _ = w.Write(wav)
		case r.Method == http.MethodGet && r.URL.Path == "/video.mp4":
			w.Header().Set("Content-Type", "video/mp4")
			_, _ = w.Write(video)
		default:
			http.NotFound(w, r)
		}
	}))
	t.Cleanup(upstream.Close)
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
	service := team.New(db)
	group, err := service.Create("owner", "测试团队")
	if err != nil {
		t.Fatal(err)
	}
	owner := team.Principal{WorkspaceID: "owner"}
	if _, _, err := service.GrantPoints(group.ID, owner, "fund", 900, ""); err != nil {
		t.Fatal(err)
	}
	_, invite, err := service.Invite(group.ID, owner, team.RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	if _, err := referencestorage.Save(dir, referencestorage.Config{Enabled: true, Endpoint: upstream.URL, Bucket: "fixture", Region: "auto", AccessKeyID: "fixture", SecretAccessKey: "fixture", PublicBaseURL: upstream.URL}); err != nil {
		t.Fatal(err)
	}
	appService := app.NewLocal(repository.New(db), dir)
	t.Cleanup(func() { _ = appService.Close() })
	config, _ := json.Marshal(map[string]any{"videoModel": "fixture::video", "imageModel": "fixture::image", "audioModel": "fixture::speech", "channels": []any{map[string]any{"id": "fixture", "enabled": true, "baseUrl": upstream.URL + "/v1", "apiKey": "fixture", "models": []string{"video", "image", "speech"}, "modelProfiles": []any{map[string]any{"model": "video", "capability": "video", "protocol": "newapi-channel-2"}, map[string]any{"model": "image", "capability": "image", "protocol": "openai-image"}, map[string]any{"model": "speech", "capability": "audio", "protocol": "openai-audio"}}}}})
	if err := appService.SaveLocalModelConfig(config); err != nil {
		t.Fatal(err)
	}
	pricing := points.New(db)
	if _, err := pricing.Save(0, []points.Rate{{ModelKey: "fixture::video", Resolution: "720p", PointsPerSecond: 27, APICostMicros: 550000, AllowPortrait: true, AllowGenerateAudio: true, AllowImageReferences: true, AllowVideoReferences: true, AllowAudioReferences: true, ReferenceRates: []points.VideoReferenceRate{{ReferenceImages: 2, ReferenceVideos: 1, ReferenceAudios: 1, GenerateAudio: true, PointsPerSecond: 41, APICostMicros: 830000}}}}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, err := pricing.SaveImageRates(0, []points.ImageRate{{ModelKey: "fixture::image", Size: "1024x1024", Quality: "standard", PointsPerImage: 8, APICostMicros: 400000, AllowReferenceImage: true, ReferenceRates: []points.ImageReferenceRate{{ReferenceImages: 2, PointsPerImage: 12, APICostMicros: 700000}}}}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, err := pricing.SaveAudioRates(0, []points.AudioRate{{ModelKey: "fixture::speech", Voice: "alloy", Format: "wav", PointsPerThousand: 1000, APICostMicrosPerThousand: 200000}}, "owner"); err != nil {
		t.Fatal(err)
	}
	workspace := team.NewCanvasWorkspace(db, appService.CanvasService(), appService.ResourceService(), appService)
	memberHandler, err := handler.NewTeamWebHandler(handler.TeamMemberHandler(service, pricing, workspace, team.NewGeneration(db, appService, appService.TaskService()), nil, "owner"), webDir)
	if err != nil {
		t.Fatal(err)
	}
	appService.StartWorker()
	t.Cleanup(func() {
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		_ = appService.StopWorker(ctx)
	})
	server := httptest.NewServer(memberHandler)
	t.Cleanup(server.Close)
	if webDir != "" {
		vite = server.URL
	}
	ctx, cancel := context.WithTimeout(context.Background(), 165*time.Second)
	defer cancel()
	cmd := exec.CommandContext(ctx, "node", "--test", "--test-name-pattern=^团队生成视频回到节点并播放$", "test/team-member-live.browser.test.mjs")
	cmd.Dir = filepath.Join("..", "..", "..", "web")
	cmd.Env = append(os.Environ(), "TEAM_FIXTURE_VITE="+vite, "TEAM_FIXTURE_BACKEND="+server.URL, "TEAM_FIXTURE_PLAYBACK_INVITE="+invite)
	output, err := cmd.CombinedOutput()
	if err != nil || !bytes.Contains(output, []byte("Generated video and audio playback advanced; generated image decoded")) {
		t.Fatalf("browser video delivery failed: %v\n%s", err, output)
	}
	t.Logf("%s", output)
	var referenceGroups map[string]any
	select {
	case request := <-requests:
		referenceGroups = map[string]any{"image_urls": request["image_urls"], "video_urls": request["video_urls"], "audio_urls": request["audio_urls"]}
		images, _ := request["image_urls"].([]any)
		if request["generate_audio"] != false || len(images) != 2 || request["seconds"] != "15" || request["resolution"] != "720p" || request["aspect_ratio"] != "9:16" {
			t.Fatalf("unexpected reference video request: %+v", request)
		}
		first, err := base64.StdEncoding.DecodeString("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/a90AAAAASUVORK5CYII=")
		if err != nil {
			t.Fatal(err)
		}
		second := append(append([]byte(nil), first...), 0)
		for index, body := range [][]byte{second, first} {
			digest := sha256.Sum256(body)
			want := fmt.Sprintf("%s/beeftv/references/%x", upstream.URL, digest)
			if images[index] != want {
				t.Fatalf("reference %d order: got %v want %s", index, images[index], want)
			}
		}
		for _, item := range []struct {
			key  string
			body []byte
		}{{"video_urls", video}, {"audio_urls", wav}} {
			digest := sha256.Sum256(item.body)
			want := fmt.Sprintf("%s/beeftv/references/%x", upstream.URL, digest)
			values, ok := request[item.key].([]any)
			if !ok || len(values) != 1 || values[0] != want {
				t.Fatalf("invalid %s: %v", item.key, request[item.key])
			}
		}
	default:
		t.Fatal("video request did not reach fixture upstream")
	}
	select {
	case request := <-requests:
		if request["seconds"] != "5" || request["resolution"] != "720p" || request["aspect_ratio"] != "16:9" || request["generate_audio"] != true || request["image_urls"] != nil || request["video_urls"] != nil || request["audio_urls"] != nil {
			t.Fatalf("unexpected sound video request: %+v", request)
		}
	default:
		t.Fatal("sound video request did not reach fixture upstream")
	}
	select {
	case request := <-requests:
		if request["seconds"] != "5" || request["resolution"] != "720p" || request["aspect_ratio"] != "9:16" || request["generate_audio"] != true {
			t.Fatalf("unexpected sound/reference video request: %+v", request)
		}
		for key, expected := range referenceGroups {
			want, _ := json.Marshal(expected)
			got, _ := json.Marshal(request[key])
			if !bytes.Equal(got, want) {
				t.Fatalf("sound/reference %s changed: got %s want %s", key, got, want)
			}
		}
	default:
		t.Fatal("sound/reference video request did not reach fixture upstream")
	}
	select {
	case request := <-imageRequests:
		images, _ := request["images"].([]string)
		first := "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/a90AAAAASUVORK5CYII="
		data, _ := base64.StdEncoding.DecodeString(first)
		second := base64.StdEncoding.EncodeToString(append(data, 0))
		if request["model"] != "image" || request["size"] != "1024x1024" || request["quality"] != "standard" || request["n"] != "1" || len(images) != 2 || images[0] != second || images[1] != first {
			t.Fatalf("unexpected image request: %+v", request)
		}
	default:
		t.Fatal("image request did not reach fixture upstream")
	}
	select {
	case request := <-audioRequests:
		if request["model"] != "speech" || request["input"] != "你好🙂" || request["voice"] != "alloy" || request["response_format"] != "wav" || request["speed"] != float64(1) {
			t.Fatalf("unexpected audio request: %+v", request)
		}
	default:
		t.Fatal("audio request did not reach fixture upstream")
	}

	var charges []model.TeamGenerationCharge
	if err := db.Where("team_id = ?", group.ID).Find(&charges).Error; err != nil {
		t.Fatal(err)
	}
	expected := map[string]struct {
		kind                      string
		points, cost, duration    int64
		generateAudio, references bool
	}{
		"silent":   {"video", 405, 8250000, 15000, false, true},
		"sound":    {"video", 135, 2750000, 5000, true, false},
		"combined": {"video", 205, 4150000, 5000, true, true},
		"image":    {"image", 12, 700000, 0, false, true},
		"speech":   {"audio", 3, 600, 0, false, false},
	}
	if len(charges) != len(expected) {
		t.Fatalf("got %d charges, want %d", len(charges), len(expected))
	}
	for _, charge := range charges {
		want, ok := expected[charge.NodeID]
		if !ok || charge.Kind != want.kind || charge.Status != "settled" || charge.Points != want.points || charge.APICostMicros != want.cost || charge.DurationMs != want.duration || charge.GenerateAudio != want.generateAudio || (charge.MediaReferenceSnapshot != "") != want.references || charge.OperationID == "" || charge.TaskID == "" {
			t.Fatalf("unexpected settled charge for %s: %+v", charge.NodeID, charge)
		}
		delete(expected, charge.NodeID)
		var events []model.TeamPointEvent
		if err := db.Where("team_id = ? AND operation_id IN ?", group.ID, []string{"generation-reserve:" + charge.ID, "generation-settled:" + charge.ID}).Order("kind").Find(&events).Error; err != nil {
			t.Fatal(err)
		}
		if len(events) != 2 || events[0].Kind != "reserve" || events[0].Amount != -want.points || events[1].Kind != "settled" || events[1].Amount != 0 {
			t.Fatalf("unexpected point events for %s: %+v", charge.NodeID, events)
		}
	}
	account, err := service.PointAccount(group.ID, owner)
	if err != nil || account.Account.Balance != 140 {
		t.Fatalf("expected 140 points after settlement, got %+v: %v", account.Account, err)
	}
	t.Log("Verified three video requests, one image edit and one speech request, ordered reference URLs, and five reservation/settlement pairs (140 points remaining)")
}

func TestTeamBrowserWithRealLocalServices(t *testing.T) {
	vite := os.Getenv("TEAM_BROWSER_VITE_URL")
	webDir := os.Getenv("TEAM_BROWSER_WEB_DIR")
	if vite == "" && webDir == "" {
		t.Skip("set TEAM_BROWSER_VITE_URL or TEAM_BROWSER_WEB_DIR to run the isolated browser integration")
	}
	dir := t.TempDir()
	db, err := database.Open(database.Config{Driver: "sqlite", DSN: filepath.Join(dir, "team.db")})
	if err != nil {
		t.Fatal(err)
	}
	if err = database.ConfigurePool(db); err != nil {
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
	service := team.New(db)
	group, err := service.Create("owner", "测试团队")
	if err != nil {
		t.Fatal(err)
	}
	owner := team.Principal{WorkspaceID: "owner"}
	if _, _, err := service.GrantPoints(group.ID, owner, "fixture-grant", 500, ""); err != nil {
		t.Fatal(err)
	}
	_, invite, err := service.Invite(group.ID, owner, team.RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, secondInvite, err := service.Invite(group.ID, owner, team.RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, adminInvite, err := service.Invite(group.ID, owner, team.RoleAdmin, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	appService := app.NewLocal(repository.New(db), dir)
	t.Cleanup(func() { _ = appService.Close() })
	if err := appService.SaveLocalModelConfig([]byte(`{"videoModel":"fixture::video","channels":[{"id":"fixture","enabled":true,"baseUrl":"https://example.invalid/v1","apiKey":"test-only","models":["video"],"modelProfiles":[{"model":"video","capability":"video","protocol":"newapi-channel-2"}]}]}`)); err != nil {
		t.Fatal(err)
	}
	pricing := points.New(db)
	if _, err := pricing.Save(0, []points.Rate{{ModelKey: "fixture::video", Resolution: "720p", PointsPerSecond: 27, APICostMicros: 550000}}, "owner"); err != nil {
		t.Fatal(err)
	}
	workspace := team.NewCanvasWorkspace(db, appService.CanvasService(), appService.ResourceService(), appService)
	memberHandler, err := handler.NewTeamWebHandler(handler.TeamMemberHandler(service, pricing, workspace, team.NewGeneration(db, appService, appService.TaskService()), nil, "owner"), webDir)
	if err != nil {
		t.Fatal(err)
	}
	server := httptest.NewServer(memberHandler)
	t.Cleanup(server.Close)
	if webDir != "" {
		vite = server.URL
	}
	cmd := exec.Command("node", "--test", "test/team-member-live.browser.test.mjs")
	cmd.Dir = filepath.Join("..", "..", "..", "web")
	cmd.Env = append(os.Environ(), "TEAM_FIXTURE_VITE="+vite, "TEAM_FIXTURE_BACKEND="+server.URL, "TEAM_FIXTURE_INVITE="+invite, "TEAM_FIXTURE_SECOND_INVITE="+secondInvite, "TEAM_FIXTURE_ADMIN_INVITE="+adminInvite, "TEAM_FIXTURE_ID="+group.ID)
	var output bytes.Buffer
	cmd.Stdout, cmd.Stderr = &output, &output
	if err := cmd.Run(); err != nil {
		t.Fatalf("browser integration failed: %v\n%s", err, output.String())
	}
}
