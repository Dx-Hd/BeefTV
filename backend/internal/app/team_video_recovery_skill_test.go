package app

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"strings"
	"sync/atomic"
	"testing"

	"gorm.io/gorm"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"
)

type recoverySkillValidator struct {
	calls atomic.Int32
	allow bool
}

func (v *recoverySkillValidator) ValidateTeamMediaSkillSendTx(_ context.Context, tx *gorm.DB, charge model.TeamGenerationCharge, skill *model.TeamMediaSkillContext) error {
	v.calls.Add(1)
	if !repository.IsAtomicTransaction(tx) || skill == nil || skill.ProofHash != charge.MediaSkillProofHash || !v.allow {
		return errors.New("synthetic skill authorization revoked")
	}
	return nil
}

func TestTeamVideoRecoveryRechecksFrozenSkill(t *testing.T) {
	for _, scenario := range []string{"allowed", "revoked", "missing-validator", "cleared-charge", "missing-wire-skill", "changed-task"} {
		t.Run(scenario, func(t *testing.T) {
			f := newManagedRefundFixture(t, "video", "reserved", false)
			f.charge.MediaSkillProofHash = strings.Repeat("a", 64)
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
			if scenario == "missing-wire-skill" {
				wire.TeamSkillContext = nil
			}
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
			validator := &recoverySkillValidator{allow: scenario != "revoked"}
			if scenario != "missing-validator" {
				f.svc.SetTeamMediaSkillSendPort(validator)
			}
			if scenario == "cleared-charge" {
				f.beforeGet = func() {
					if err := f.db.Model(&model.TeamGenerationCharge{}).Where("id = ?", f.charge.ID).Update("media_skill_proof_hash", "").Error; err != nil {
						t.Error(err)
					}
				}
			}
			if scenario == "changed-task" {
				f.task.InputJSON = `{"mode":"video","config":{"channelId":"beeftv"},"prompt":"changed after submission"}`
				if err := f.db.Save(&f.task).Error; err != nil {
					t.Fatal(err)
				}
			}
			token, service := managedVideoRecoverySession(t, f)
			_, _ = service.RecoverOriginalMedia(f.base, token, f.task.ID)
			f.mu.Lock()
			defer f.mu.Unlock()
			if len(f.gets) == 0 || f.gets[0] != "original-ref-0001" {
				t.Fatalf("original task was not queried: %v", f.gets)
			}
			if scenario == "allowed" || scenario == "changed-task" {
				if validator.calls.Load() != 1 || len(f.posts) != 1 || f.posts[0] != "original-ref-0001" || !bytes.Equal(f.postBodies[0], f.body) {
					t.Fatalf("authorized recovery changed the original request or skipped the fence: checks=%d posts=%v", validator.calls.Load(), f.posts)
				}
			} else if len(f.posts) != 0 {
				t.Fatalf("unauthorized recovery sent %d requests", len(f.posts))
			} else if scenario == "revoked" && validator.calls.Load() != 1 {
				t.Fatal("revoked recovery did not reach the skill fence")
			}
			f.checkCharge(t, "reserved", 90)
		})
	}
}
