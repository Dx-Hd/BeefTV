package app

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

type recoveryCharacterValidator struct {
	calls atomic.Int32
	allow bool
}

func (*recoveryCharacterValidator) ValidateTeamMediaSkillSendTx(context.Context, *gorm.DB, model.TeamGenerationCharge, *model.TeamMediaSkillContext) error {
	return nil
}

func (v *recoveryCharacterValidator) ValidateTeamMediaCharacterSendTx(_ context.Context, tx *gorm.DB, charge model.TeamGenerationCharge, task model.Task, character *model.TeamMediaCharacterContext) error {
	v.calls.Add(1)
	if !v.allow || !repository.IsAtomicTransaction(tx) || charge.Status != "reserved" || task.ID != charge.TaskID || character == nil || character.ProofHash != charge.MediaCharacterProofHash {
		return errors.New("synthetic character authorization revoked")
	}
	return nil
}

func TestTeamMediaCharacterRecoveryRechecksFrozenRequest(t *testing.T) {
	for _, kind := range []string{"image", "video"} {
		for _, scenario := range []string{"allowed", "revoked", "missing-validator", "missing-wire", "changed-task", "settled", "accepted", "usage-complete"} {
			t.Run(kind+"/"+scenario, func(t *testing.T) {
				f := newManagedRefundFixture(t, kind, "reserved", false)
				f.charge.MediaCharacterProofHash = strings.Repeat("c", 64)
				if err := f.db.Model(&model.TeamGenerationCharge{}).Where("id = ?", f.charge.ID).Update("media_character_proof_hash", f.charge.MediaCharacterProofHash).Error; err != nil {
					t.Fatal(err)
				}
				character := &model.TeamMediaCharacterContext{ProofHash: f.charge.MediaCharacterProofHash, EffectivePrompt: "fixture"}
				input, err := json.Marshal(generation.Input{Mode: kind, Prompt: "fixture", Config: generation.Config{ChannelID: "beeftv"}, TeamCharacterContext: character})
				if err != nil {
					t.Fatal(err)
				}
				f.task.InputJSON = string(input)
				if err := f.db.Save(&f.task).Error; err != nil {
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
				wire.TeamCharacterContext = character
				if scenario == "missing-wire" {
					wire.TeamCharacterContext = nil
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
				validator := &recoveryCharacterValidator{allow: scenario != "revoked" && scenario != "accepted" && scenario != "usage-complete"}
				if scenario != "missing-validator" {
					f.svc.SetTeamMediaSkillSendPort(validator)
				}
				switch scenario {
				case "changed-task":
					f.beforeGet = func() {
						if err := f.db.Model(&model.Task{}).Where("id = ?", f.task.ID).Update("input_json", f.task.InputJSON+" ").Error; err != nil {
							t.Error(err)
						}
					}
				case "settled":
					f.beforeGet = func() {
						if err := f.db.Model(&model.TeamGenerationCharge{}).Where("id = ?", f.charge.ID).Update("status", "settled").Error; err != nil {
							t.Error(err)
						}
					}
				case "accepted":
					f.accepted = true
				case "usage-complete":
					f.accepted = true
					if err := f.db.Model(&model.Task{}).Where("id = ?", f.task.ID).Update("beef_usage_state", "completed").Error; err != nil {
						t.Fatal(err)
					}
				}
				token, service := managedVideoRecoverySession(t, f)
				if scenario == "usage-complete" {
					status, err := service.StatusByTask(token, f.task.ID)
					if err != nil || status.Outcome == nil || status.Outcome.Reason != "provider_result_pending" {
						t.Fatalf("completed provider usage had wrong outcome: %+v %v", status.Outcome, err)
					}
				}
				recoveryCtx := f.base
				if scenario == "accepted" || scenario == "usage-complete" {
					var cancel context.CancelFunc
					recoveryCtx, cancel = context.WithTimeout(recoveryCtx, 500*time.Millisecond)
					defer cancel()
				}
				_, _ = service.RecoverOriginalMedia(recoveryCtx, token, f.task.ID)
				f.mu.Lock()
				defer f.mu.Unlock()
				if len(f.gets) == 0 || f.gets[0] != "original-ref-0001" {
					t.Fatalf("original task was not queried: %v", f.gets)
				}
				if scenario == "allowed" {
					if validator.calls.Load() != 1 || len(f.posts) != 1 || f.posts[0] != "original-ref-0001" || !bytes.Equal(f.postBodies[0], f.body) {
						t.Fatalf("recovery changed the original request or skipped the fence: checks=%d posts=%v", validator.calls.Load(), f.posts)
					}
				} else if len(f.posts) != 0 {
					t.Fatalf("%s recovery posted %d requests", scenario, len(f.posts))
				} else if scenario == "revoked" && validator.calls.Load() != 1 {
					t.Fatal("revoked recovery did not reach the character fence")
				} else if (scenario == "accepted" || scenario == "usage-complete") && validator.calls.Load() != 0 {
					t.Fatal("receipt-only query unnecessarily rechecked character references")
				}
				if scenario == "usage-complete" {
					f.checkCharge(t, "settled", 90)
				} else if scenario != "settled" {
					f.checkCharge(t, "reserved", 90)
				}
			})
		}
	}
}
