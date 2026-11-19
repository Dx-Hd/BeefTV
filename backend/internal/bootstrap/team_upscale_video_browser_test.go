package bootstrap

import (
	"bytes"
	"context"
	"encoding/json"
	"net/url"
	"os"
	"os/exec"
	"path/filepath"
	"testing"
	"time"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/team"

	"gorm.io/gorm"
)

func verifyTeamUpscaleVideoBrowser(t *testing.T, db *gorm.DB, workspace *team.CanvasWorkspace, memberToken, teamID, resourceID, backend string, posts func() int32) {
	t.Helper()
	vite := os.Getenv("TEAM_UPSCALE_VIDEO_UI_VITE")
	if vite == "" {
		return
	}
	origin, err := url.Parse(vite)
	if err != nil || origin.Scheme != "http" || origin.Hostname() != "127.0.0.1" || origin.Path != "" || origin.User != nil {
		t.Fatal("browser frontend must use a loopback server")
	}
	document, _ := json.Marshal(map[string]any{
		"id": "video-browser", "title": "视频超分画布", "revision": 0,
		"nodes": []any{
			map[string]any{"id": "source-node", "type": "video", "title": "测试视频", "position": map[string]any{"x": 40, "y": 100}, "width": 260, "height": 240, "metadata": map[string]any{"status": "success", "assetId": "source-asset", "storageKey": "resource:" + resourceID, "naturalWidth": 64, "naturalHeight": 64}},
			map[string]any{"id": "processor", "type": "upscale", "title": "超分处理", "position": map[string]any{"x": 380, "y": 100}, "width": 280, "height": 240, "metadata": map[string]any{"upscale": map[string]any{"channelId": "beeftv", "scale": 2, "image": map[string]any{"mode": "precision", "model": "Standard V2", "outputFormat": "png"}, "video": map[string]any{"mode": "precision", "model": "Proteus"}}}},
		},
		"connections": []any{map[string]any{"id": "input-edge", "fromNodeId": "source-node", "toNodeId": "processor"}}, "chatSessions": []any{},
	})
	if _, err := workspace.CreateCanvas(memberToken, document); err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 180*time.Second)
	defer cancel()
	command := exec.CommandContext(ctx, "node", "test/fixtures/team-upscale-video-ui-driver.mjs", vite, backend, teamID)
	command.Dir = filepath.Join("..", "..", "..", "web")
	output, err := command.CombinedOutput()
	if err != nil || !bytes.Contains(output, []byte("team video upscale browser passed")) {
		t.Fatalf("video upscale browser failed: %v\n%s", err, output)
	}
	deadline := time.Now().Add(30 * time.Second)
	var charge model.TeamGenerationCharge
	var canvas struct {
		Nodes []struct {
			Type     string `json:"type"`
			Metadata struct {
				TaskID     string `json:"taskId"`
				StorageKey string `json:"storageKey"`
				AssetID    string `json:"assetId"`
			} `json:"metadata"`
		} `json:"nodes"`
	}
	bound := false
	for time.Now().Before(deadline) {
		if err := db.Where("team_id = ? AND canvas_id = ?", teamID, "video-browser").First(&charge).Error; err == nil {
			raw, readErr := workspace.Canvas(memberToken, "video-browser")
			if readErr == nil && json.Unmarshal(raw, &canvas) == nil {
				for _, node := range canvas.Nodes {
					if node.Type == "video" && node.Metadata.TaskID == charge.TaskID && node.Metadata.StorageKey != "" && node.Metadata.AssetID != "" {
						bound = true
					}
				}
			}
			if bound && charge.Status == "settled" {
				break
			}
		}
		time.Sleep(50 * time.Millisecond)
	}
	var count int64
	var account model.TeamPointAccount
	if err := db.Model(&model.TeamGenerationCharge{}).Where("team_id = ? AND canvas_id = ?", teamID, "video-browser").Count(&count).Error; err != nil || !bound || charge.Status != "settled" || charge.Points != 8 || count != 1 || posts() != 2 {
		var task model.Task
		_ = db.First(&task, "id = ?", charge.TaskID).Error
		t.Fatalf("browser video did not settle once: bound=%v charge=%s task=%s stage=%s taskError=%s points=%d charges=%d posts=%d err=%v", bound, charge.Status, task.Status, task.Stage, task.Error, charge.Points, count, posts(), err)
	}
	if err := db.First(&account, "team_id = ?", teamID).Error; err != nil || account.Balance != 84 {
		t.Fatalf("browser video balance=%d err=%v", account.Balance, err)
	}
}
