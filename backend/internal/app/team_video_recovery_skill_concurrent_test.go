package app

import (
	"bytes"
	"encoding/json"
	"strings"
	"testing"
	"time"

	"infinite-canvas/backend/internal/model"
)

func TestConcurrentTeamVideoRecoveryWithSkillUsesOneSend(t *testing.T) {
	f := newManagedRefundFixture(t, "video", "reserved", true)
	f.charge.MediaSkillProofHash = strings.Repeat("e", 64)
	if err := f.db.Model(&model.TeamGenerationCharge{}).Where("id = ?", f.charge.ID).Update("media_skill_proof_hash", f.charge.MediaSkillProofHash).Error; err != nil {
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
	wire.TeamSkillContext = &model.TeamMediaSkillContext{SourcePrompt: "@[skill:synthetic]", EffectivePrompt: "fixture", ProofHash: f.charge.MediaSkillProofHash}
	encoded, err := json.Marshal(wire)
	if err != nil {
		t.Fatal(err)
	}
	row.RequestCipher, err = f.svc.encryptSettingSecret(string(encoded))
	if err != nil {
		t.Fatal(err)
	}
	if err := f.db.Save(row).Error; err != nil {
		t.Fatal(err)
	}
	validator := &recoverySkillValidator{allow: true}
	f.svc.SetTeamMediaSkillSendPort(validator)
	token, service := managedVideoRecoverySession(t, f)
	finished := make(chan error, 2)
	go func() { _, err := service.RecoverOriginalMedia(f.base, token, f.task.ID); finished <- err }()
	select {
	case <-f.entered:
	case <-time.After(10 * time.Second):
		close(f.release)
		t.Fatal("first recovery did not reach the upstream")
	}
	go func() { _, err := service.RecoverOriginalMedia(f.base, token, f.task.ID); finished <- err }()
	close(f.release)
	for i := 0; i < 2; i++ {
		select {
		case <-finished:
		case <-time.After(10 * time.Second):
			t.Fatal("concurrent recovery did not finish")
		}
	}
	f.mu.Lock()
	defer f.mu.Unlock()
	if validator.calls.Load() != 1 || len(f.posts) != 1 || f.posts[0] != "original-ref-0001" || !bytes.Equal(f.postBodies[0], f.body) {
		t.Fatalf("concurrent recovery did not preserve one authorized original request: checks=%d posts=%v", validator.calls.Load(), f.posts)
	}
	f.checkCharge(t, "reserved", 90)
}
