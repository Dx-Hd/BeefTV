package team

import (
	"fmt"
	"strings"
	"testing"
	"time"

	"infinite-canvas/backend/internal/canvas"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"
)

func TestCanvasExportUsesCompleteTeamList(t *testing.T) {
	service, db, group, owner := fixture(t)
	_, invite, err := service.Invite(group.ID, owner, RoleViewer, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, viewer, err := service.Join(invite, "export-viewer", "查看者", "a-secure-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	other, err := service.Create("owner", "其他团队")
	if err != nil {
		t.Fatal(err)
	}
	for i := 0; i < 57; i++ {
		record := model.CanvasProject{ID: fmt.Sprintf("canvas-%03d", i), UserID: group.ID, Revision: 1, Title: "画布", PayloadJSON: `{"nodes":[],"connections":[],"large":9007199254740993}`}
		if err := db.Create(&record).Error; err != nil {
			t.Fatal(err)
		}
	}
	if err := db.Create(&model.CanvasProject{ID: "foreign-canvas", UserID: other.ID, Revision: 1, Title: "其他", PayloadJSON: `{"nodes":[],"connections":[]}`}).Error; err != nil {
		t.Fatal(err)
	}
	workspace := NewCanvasWorkspace(db, canvas.New(repository.New(db), nil), nil, nil)
	list, err := workspace.Canvases(viewer)
	if err != nil || len(list) != 57 {
		t.Fatalf("team list count = %d, error = %v", len(list), err)
	}
	for _, document := range list {
		if strings.Contains(string(document), "foreign-canvas") || !strings.Contains(string(document), "9007199254740993") {
			t.Fatalf("unexpected document: %s", document)
		}
	}
}
