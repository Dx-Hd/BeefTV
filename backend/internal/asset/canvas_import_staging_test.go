package asset

import (
	"bytes"
	"errors"
	"fmt"
	"io"
	"testing"

	"infinite-canvas/backend/internal/database"
	"infinite-canvas/backend/internal/model"

	"gorm.io/gorm"
)

type canvasImportStuckQuota struct {
	nopQuota
	pending bool
}

type canvasImportRecoverableQuota struct {
	nopQuota
	pending bool
}

type canvasImportTrackingQuota struct {
	recordingQuota
	committed bool
}

func (q *canvasImportTrackingQuota) Commit(string, int64, string) { q.committed = true }

func (q *canvasImportRecoverableQuota) ReserveUpload(_ string, _ int64, _ string) (string, error) {
	q.pending = true
	return "day", nil
}
func (q *canvasImportRecoverableQuota) Release(string, string, int64, string) { q.pending = false }
func (q *canvasImportRecoverableQuota) PendingBytes(string, string) (int64, bool) {
	return 1, q.pending
}

func (q *canvasImportStuckQuota) ReserveUpload(_ string, _ int64, _ string) (string, error) {
	q.pending = true
	return "day", nil
}
func (q *canvasImportStuckQuota) Release(string, string, int64, string)     {}
func (q *canvasImportStuckQuota) PendingBytes(string, string) (int64, bool) { return 1, q.pending }

func TestCanvasImportStageReportsUnreleasedQuota(t *testing.T) {
	svc, repo, _ := newTestDomain(t)
	if err := database.MigrateLocalSchema(repo.DB()); err != nil {
		t.Fatal(err)
	}
	svc.quota = &canvasImportStuckQuota{}
	stage, err := svc.PlanCanvasImport("team-a", []CanvasImportFile{{Kind: "image", MimeType: "image/png", Data: []byte("synthetic")}})
	if err != nil {
		t.Fatal(err)
	}
	if err := stage.Write(); err != nil {
		t.Fatal(err)
	}
	if err := stage.Finish(false); err == nil {
		t.Fatal("unfinished quota was reported as cleaned")
	}
}

func TestCanvasImportRecoveryReleasesOriginalQuotaOwner(t *testing.T) {
	svc, _, _ := newTestDomain(t)
	owner := &canvasImportRecoverableQuota{}
	svc.quota = owner
	stage, err := svc.PlanCanvasImport("team-a", []CanvasImportFile{{Kind: "image", MimeType: "image/png", Data: []byte("synthetic"), Width: 1, Height: 1}})
	if err != nil {
		t.Fatal(err)
	}
	if err := stage.Write(); err != nil {
		t.Fatal(err)
	}
	item := stage.Items()[0]
	if err := svc.blobs.Delete(item.Resource.ObjectKey); err != nil {
		t.Fatal(err)
	}
	other := &Service{repo: svc.repo, blobs: svc.blobs, quota: &canvasImportRecoverableQuota{}}
	if err := other.FinishRecoveredCanvasImportItem(item, false); err != nil {
		t.Fatal(err)
	}
	if owner.pending {
		t.Fatal("original service still holds in-memory quota")
	}
	if _, exists := canvasImportQuotaOwners.Load(svc.canvasImportQuotaKey(item.Resource.UserID, item.Identity)); exists {
		t.Fatal("recovered quota owner remains registered")
	}
}

func TestCanvasImportStageRollbackAndExclusiveFiles(t *testing.T) {
	svc, repo, _ := newTestDomain(t)
	if err := database.MigrateLocalSchema(repo.DB()); err != nil {
		t.Fatal(err)
	}
	quota := &recordingQuota{}
	svc.quota = quota
	input := []CanvasImportFile{{Kind: "image", MimeType: "image/png", Data: []byte("synthetic"), Width: 1, Height: 1}}
	stage, err := svc.PlanCanvasImport("team-a", input)
	if err != nil {
		t.Fatal(err)
	}
	item := stage.Items()[0]
	if err := stage.Write(); err != nil {
		t.Fatal(err)
	}
	if err := repo.DB().Transaction(func(tx *gorm.DB) error {
		if err := stage.Publish(tx); err != nil {
			return err
		}
		return io.ErrUnexpectedEOF
	}); !errors.Is(err, io.ErrUnexpectedEOF) {
		t.Fatalf("rollback: %v", err)
	}
	if err := stage.Finish(false); err != nil {
		t.Fatal(err)
	}
	if err := svc.blobs.Exists(item.Resource.ObjectKey); err == nil {
		t.Fatal("rolled-back bytes remain")
	}
	if quota.reserved != 0 {
		t.Fatalf("quota still reserved: %d", quota.reserved)
	}

	collision, err := svc.PlanCanvasImport("team-a", input)
	if err != nil {
		t.Fatal(err)
	}
	otherKey := collision.Items()[0].Resource.ObjectKey
	if err := svc.blobs.Write(otherKey, bytes.NewReader([]byte("another team's bytes"))); err != nil {
		t.Fatal(err)
	}
	foreign := &model.Resource{ID: "other-resource", UserID: "team-b", Provider: "local", ObjectKey: otherKey, Status: model.ResourceStatusReady}
	if err := repo.DB().Create(foreign).Error; err != nil {
		t.Fatal(err)
	}
	if err := collision.Write(); err == nil {
		t.Fatal("existing file was overwritten")
	}
	if err := collision.Finish(false); err != nil {
		t.Fatal(err)
	}
	file, err := svc.blobs.Open(otherKey)
	if err != nil {
		t.Fatal(err)
	}
	body, err := io.ReadAll(file)
	_ = file.Close()
	if err != nil || string(body) != "another team's bytes" {
		t.Fatalf("foreign bytes changed: %q %v", body, err)
	}
	if quota.reserved != 0 {
		t.Fatalf("quota still reserved after collision: %d", quota.reserved)
	}
}

func TestCanvasImportRejectsUnsafeOwnerIDs(t *testing.T) {
	svc, _, _ := newTestDomain(t)
	for _, userID := range []string{"", ".", "..", "team/other", `team\\other`, "C:other"} {
		if _, err := svc.PlanCanvasImport(userID, nil); err == nil {
			t.Fatalf("accepted unsafe owner %q", userID)
		}
	}
}

func TestCanvasImportStageKeepsChangedOrReferencedFiles(t *testing.T) {
	svc, repo, _ := newTestDomain(t)
	if err := database.MigrateLocalSchema(repo.DB()); err != nil {
		t.Fatal(err)
	}
	quota := &recordingQuota{}
	svc.quota = quota
	stage, err := svc.PlanCanvasImport("team-a", []CanvasImportFile{{Kind: "image", MimeType: "image/png", Data: []byte("synthetic"), Width: 1, Height: 1}})
	if err != nil {
		t.Fatal(err)
	}
	if err := stage.Write(); err != nil {
		t.Fatal(err)
	}
	item := stage.Items()[0]
	if err := svc.blobs.Write(item.Resource.ObjectKey, bytes.NewReader([]byte("other bytes"))); err != nil {
		t.Fatal(err)
	}
	if err := stage.Finish(false); err == nil {
		t.Fatal("changed file was treated as an owned temporary file")
	}
	file, err := svc.blobs.Open(item.Resource.ObjectKey)
	if err != nil {
		t.Fatal(err)
	}
	body, err := io.ReadAll(file)
	_ = file.Close()
	if err != nil || string(body) != "other bytes" || quota.reserved == 0 {
		t.Fatalf("changed file or quota lost: %q quota=%d err=%v", body, quota.reserved, err)
	}
}

func TestCanvasImportStagePreservesUnverifiedPublishedIdentity(t *testing.T) {
	for _, uploadKey := range []any{nil, "different-upload-key"} {
		t.Run(fmt.Sprint(uploadKey), func(t *testing.T) {
			svc, repo, _ := newTestDomain(t)
			quota := &canvasImportTrackingQuota{}
			svc.quota = quota
			stage, err := svc.PlanCanvasImport("team-a", []CanvasImportFile{{Kind: "image", MimeType: "image/png", Data: []byte("synthetic"), Width: 1, Height: 1}})
			if err != nil {
				t.Fatal(err)
			}
			if err := stage.Write(); err != nil {
				t.Fatal(err)
			}
			item := stage.Items()[0]
			if err := repo.DB().Transaction(stage.Publish); err != nil {
				t.Fatal(err)
			}
			if err := repo.DB().Model(&model.Resource{}).Where("id = ?", item.Resource.ID).UpdateColumn("upload_key", uploadKey).Error; err != nil {
				t.Fatal(err)
			}
			if err := stage.Finish(false); err == nil {
				t.Fatal("unverified resource was treated as the published import")
			}
			if quota.committed || quota.reserved != item.Resource.Size {
				t.Fatalf("unverified reservation was settled: committed=%v reserved=%d", quota.committed, quota.reserved)
			}
			if err := svc.blobs.Exists(item.Resource.ObjectKey); err != nil {
				t.Fatalf("unverified resource was removed: %v", err)
			}
		})
	}
}

func TestCanvasImportStageKeepsPublishedResources(t *testing.T) {
	svc, repo, _ := newTestDomain(t)
	stage, err := svc.PlanCanvasImport("team-a", []CanvasImportFile{{Kind: "image", MimeType: "image/png", Data: []byte("synthetic"), Width: 1, Height: 1}})
	if err != nil {
		t.Fatal(err)
	}
	item := stage.Items()[0]
	if err := stage.Write(); err != nil {
		t.Fatal(err)
	}
	if err := repo.DB().Transaction(stage.Publish); err != nil {
		t.Fatal(err)
	}
	if err := stage.Finish(false); err != nil {
		t.Fatal(err)
	}
	if err := svc.blobs.Exists(item.Resource.ObjectKey); err != nil {
		t.Fatalf("published bytes removed: %v", err)
	}
	stored, err := repo.ResourceForUser("team-a", item.Resource.ID)
	if err != nil || stored.Status != model.ResourceStatusReady {
		t.Fatalf("resource=%+v err=%v", stored, err)
	}
}
