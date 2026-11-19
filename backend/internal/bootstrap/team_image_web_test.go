package bootstrap

import (
	"bytes"
	"context"
	"encoding/base64"
	"encoding/json"
	"image"
	"image/png"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/database"
	"infinite-canvas/backend/internal/handler"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/repository"
	"infinite-canvas/backend/internal/team"
)

func TestTeamBrowserAdvancedImageDelivery(t *testing.T) {
	vite := os.Getenv("TEAM_BROWSER_VITE_URL")
	if vite == "" {
		t.Skip("set TEAM_BROWSER_VITE_URL to run the isolated advanced image browser integration")
	}
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
	picture := "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/a90AAAAASUVORK5CYII="
	var mask bytes.Buffer
	if err := png.Encode(&mask, image.NewRGBA(image.Rect(0, 0, 1, 1))); err != nil {
		t.Fatal(err)
	}
	encodedMask := base64.StdEncoding.EncodeToString(mask.Bytes())
	requests := make(chan map[string]any, 3)
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		request := map[string]any{}
		switch r.URL.Path {
		case "/v1/images/generations":
			if r.Method != http.MethodPost || json.NewDecoder(r.Body).Decode(&request) != nil {
				w.WriteHeader(http.StatusBadRequest)
				return
			}
			request["operation"] = "generate"
		case "/v1/images/edits":
			if r.Method != http.MethodPost || r.ParseMultipartForm(2<<20) != nil {
				w.WriteHeader(http.StatusBadRequest)
				return
			}
			defer r.MultipartForm.RemoveAll()
			for _, key := range []string{"model", "prompt", "n", "size", "quality", "background"} {
				request[key] = r.FormValue(key)
			}
			for _, key := range []string{"image", "mask"} {
				files := []string{}
				for _, fileHeader := range r.MultipartForm.File[key] {
					file, err := fileHeader.Open()
					if err != nil {
						w.WriteHeader(http.StatusBadRequest)
						return
					}
					data, err := io.ReadAll(file)
					_ = file.Close()
					if err != nil {
						w.WriteHeader(http.StatusBadRequest)
						return
					}
					files = append(files, base64.StdEncoding.EncodeToString(data))
				}
				request[key] = files
			}
			request["operation"] = "edit"
		default:
			http.NotFound(w, r)
			return
		}
		select {
		case requests <- request:
		default:
			w.WriteHeader(http.StatusTooManyRequests)
			return
		}
		result := picture
		if request["background"] == "transparent" {
			result = encodedMask
		}
		w.Header().Set("Content-Type", "application/json")
		_ = json.NewEncoder(w).Encode(map[string]any{"data": []any{map[string]any{"b64_json": result}}})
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
	connection, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = connection.Close() })
	if err := database.MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&model.Workspace{ID: "owner", Name: "owner"}).Error; err != nil {
		t.Fatal(err)
	}
	teams := team.New(db)
	group, err := teams.Create("owner", "高级图片团队")
	if err != nil {
		t.Fatal(err)
	}
	owner := team.Principal{WorkspaceID: "owner"}
	if _, _, err := teams.GrantPoints(group.ID, owner, "fund", 100, ""); err != nil {
		t.Fatal(err)
	}
	_, invitation, err := teams.Invite(group.ID, owner, team.RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	service := app.NewLocal(repository.New(db), dir)
	t.Cleanup(func() { _ = service.Close() })
	config, _ := json.Marshal(map[string]any{"imageModel": "fixture::gpt-image-fixture", "channels": []any{map[string]any{"id": "fixture", "enabled": true, "baseUrl": upstream.URL + "/v1", "apiKey": "fixture", "models": []string{"gpt-image-fixture"}, "modelProfiles": []any{map[string]any{"model": "gpt-image-fixture", "capability": "image", "protocol": "openai-image"}}}}})
	if err := service.SaveLocalModelConfig(config); err != nil {
		t.Fatal(err)
	}
	pricing := points.New(db)
	if _, err := pricing.SaveImageRates(0, []points.ImageRate{{ModelKey: "fixture::gpt-image-fixture", Size: "1024x1024", Quality: "medium", PointsPerImage: 8, APICostMicros: 400000, AdvancedRates: []points.ImageAdvancedRate{{TransparentBackground: true, PointsPerImage: 10, APICostMicros: 600000}, {ReferenceImages: 1, HasMask: true, PointsPerImage: 16, APICostMicros: 900000}, {ReferenceImages: 1, HasMask: true, TransparentBackground: true, PointsPerImage: 20, APICostMicros: 1100000}}}}, "owner"); err != nil {
		t.Fatal(err)
	}
	workspace := team.NewCanvasWorkspace(db, service.CanvasService(), service.ResourceService(), service)
	member := handler.TeamMemberHandler(teams, pricing, workspace, team.NewGeneration(db, service, service.TaskService()), nil, "owner")
	server := httptest.NewServer(member)
	t.Cleanup(server.Close)
	service.StartWorker()
	t.Cleanup(func() {
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		_ = service.StopWorker(ctx)
	})
	cmd := exec.Command("node", "--test", "test/team-advanced-images-live.browser.test.mjs")
	cmd.Dir = filepath.Join("..", "..", "..", "web")
	cmd.Env = append(os.Environ(), "TEAM_ADVANCED_VITE="+vite, "TEAM_ADVANCED_BACKEND="+server.URL, "TEAM_ADVANCED_INVITE="+invitation, "TEAM_ADVANCED_MASK="+encodedMask)
	var output bytes.Buffer
	cmd.Stdout, cmd.Stderr = &output, &output
	if err := cmd.Run(); err != nil {
		t.Fatalf("advanced image browser failed: %v\n%s", err, output.String())
	}
	for index, expected := range []struct {
		operation, prompt, background string
	}{{"generate", "透明图片", "transparent"}, {"edit", "局部重绘", ""}, {"edit", "透明局部重绘", "transparent"}} {
		select {
		case request := <-requests:
			if request["model"] != "gpt-image-fixture" || request["size"] != "1024x1024" || request["quality"] != "medium" || request["operation"] != expected.operation || request["prompt"] != expected.prompt || (expected.background != "" && request["background"] != expected.background) {
				t.Fatalf("advanced request %d changed: %+v", index, request)
			}
			if expected.operation == "edit" {
				images, _ := request["image"].([]string)
				masks, _ := request["mask"].([]string)
				if len(images) != 1 || images[0] != picture || len(masks) != 1 || masks[0] != encodedMask || request["n"] != "1" || request["background"] != expected.background {
					t.Fatalf("source or mask bytes changed: %+v", request)
				}
			} else if request["n"] != float64(1) {
				t.Fatalf("wrong transparent image count: %+v", request)
			}
		default:
			t.Fatalf("advanced request %d did not reach fixture upstream", index)
		}
	}
	var charges []model.TeamGenerationCharge
	if err := db.Where("team_id = ?", group.ID).Order("created_at ASC").Find(&charges).Error; err != nil || len(charges) != 3 {
		t.Fatalf("wrong advanced image charge count: %+v %v", charges, err)
	}
	var totalPoints, totalCost int64
	for _, charge := range charges {
		if charge.Status != "settled" || (charge.HasMask && charge.MediaReferenceSnapshot == "") {
			t.Fatalf("advanced image not settled with its mask: %+v", charge)
		}
		totalPoints += charge.Points
		totalCost += charge.APICostMicros
	}
	if totalPoints != 46 || totalCost != 2600000 || charges[0].HasMask || !charges[0].TransparentBackground || !charges[1].HasMask || charges[1].TransparentBackground || !charges[2].HasMask || !charges[2].TransparentBackground {
		t.Fatalf("advanced image price snapshots changed: %+v", charges)
	}
}
