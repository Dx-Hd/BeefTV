package app

import (
	"bytes"
	"encoding/json"
	"testing"

	"infinite-canvas/backend/internal/model"
)

func TestTeamVideoRecoveryUsesFrozenPriceBinding(t *testing.T) {
	for _, change := range []string{"unchanged", "price", "frames"} {
		t.Run(change, func(t *testing.T) {
			f := newManagedRefundFixture(t, "video", "reserved", false)
			f.charge.MediaReferenceSnapshot = "video-frames-v2:synthetic-original"
			if err := f.db.Model(&model.TeamGenerationCharge{}).Where("id = ?", f.charge.ID).Update("media_reference_snapshot", f.charge.MediaReferenceSnapshot).Error; err != nil {
				t.Fatal(err)
			}
			attempt, err := f.svc.repo.LatestRouteAttempt(f.task.ID)
			if err != nil {
				t.Fatal(err)
			}
			row, err := f.svc.repo.ImageSubmission(attempt.ID, f.task.ID, f.task.UserID)
			if err != nil {
				t.Fatal(err)
			}
			wire, err := f.svc.imageSubmissionWire(row)
			if err != nil {
				t.Fatal(err)
			}
			wire.TeamChargeFingerprint = model.TeamGenerationChargeFingerprint(f.charge)
			data, err := json.Marshal(wire)
			if err != nil {
				t.Fatal(err)
			}
			row.RequestCipher, err = f.svc.encryptSettingSecret(string(data))
			if err != nil {
				t.Fatal(err)
			}
			if err := f.db.Save(row).Error; err != nil {
				t.Fatal(err)
			}
			if change != "unchanged" {
				f.beforeGet = func() {
					column, value := "points", any(11)
					if change == "frames" {
						column, value = "media_reference_snapshot", "video-frames-v2:synthetic-changed"
					}
					if err := f.db.Model(&model.TeamGenerationCharge{}).Where("id = ?", f.charge.ID).Update(column, value).Error; err != nil {
						t.Error(err)
					}
				}
			}
			token, service := managedVideoRecoverySession(t, f)
			_, _ = service.RecoverOriginalMedia(f.base, token, f.task.ID)
			f.mu.Lock()
			defer f.mu.Unlock()
			if len(f.gets) == 0 || f.gets[0] != "original-ref-0001" {
				t.Fatalf("original task was not queried: %v", f.gets)
			}
			if change != "unchanged" {
				if len(f.posts) != 0 {
					t.Fatal("a request with a different charge binding was resubmitted")
				}
			} else if len(f.posts) != 1 || f.posts[0] != "original-ref-0001" || !bytes.Equal(f.postBodies[0], f.body) {
				t.Fatalf("the unchanged original request was not resubmitted: %v", f.posts)
			}
			f.checkCharge(t, "reserved", 90)
		})
	}
}
