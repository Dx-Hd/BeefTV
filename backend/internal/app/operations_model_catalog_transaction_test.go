package app

import (
	"context"
	"testing"
	"time"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/modelcatalog"
	"infinite-canvas/backend/internal/operations"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

func TestHostedCatalogUsesTransactionConnection(t *testing.T) {
	svc, db := newModelCatalogTestService(t)
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	err := db.WithContext(ctx).Transaction(func(tx *gorm.DB) error {
		channel := model.ModelChannel{ID: "fixture", Scope: model.ChannelScopeSystem, Name: "Fixture", Enabled: true}
		if err := tx.Create(&channel).Error; err != nil {
			return err
		}
		if err := tx.Create(&model.ChannelModel{ID: "fixture-model", ChannelID: channel.ID, ModelKey: "fixture", Capability: "audio", Protocol: "audio", Enabled: true}).Error; err != nil {
			return err
		}
		reader := svc.BindDomain(tx).(operations.ModelCatalogReader)
		catalog, err := reader.AgentModelCatalog()
		if err != nil {
			return err
		}
		if catalog.Source != modelcatalog.CatalogSourceSystem || len(catalog.Channels) != 1 || catalog.Channels[0].ID != channel.ID {
			t.Fatalf("transaction did not see its own catalog: %+v", catalog)
		}
		if err := tx.Create(&model.SystemSetting{Key: featureAvailabilitySettingKey, ValueJSON: `{"frontendModelsEnabled":true}`}).Error; err != nil {
			return err
		}
		if _, err := reader.AgentModelCatalog(); err == nil {
			t.Fatal("transaction must reject the unavailable frontend catalog")
		}
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}
}

func TestHostedCatalogUsesImmediateSendTransaction(t *testing.T) {
	f := newManagedRefundFixture(t, "video", "reserved", false)
	f.svc.mode = serviceModeHosted
	sqlDB, err := f.db.DB()
	if err != nil {
		t.Fatal(err)
	}
	sqlDB.SetMaxOpenConns(1)
	expires := time.Now().Add(time.Minute)
	f.task.LeaseOwner, f.task.LeaseExpiresAt = "manual-recovery:catalog", &expires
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
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	repo := repository.New(f.db.WithContext(ctx))
	checked := false
	_, err = repo.ClaimTeamMediaSubmissionSend(row, f.task, "video", 0, model.TeamGenerationChargeFingerprint(f.charge), &f.task.InputJSON, "", "catalog-check", expires, false, func(tx *gorm.DB, _ model.TeamGenerationCharge) error {
		checked = repository.IsAtomicTransaction(tx)
		catalog, err := f.svc.BindDomain(tx).(operations.ModelCatalogReader).AgentModelCatalog()
		if err == nil && catalog.Source != modelcatalog.CatalogSourceSystem {
			t.Fatal("unexpected hosted catalog source")
		}
		return err
	})
	if err != nil || !checked {
		t.Fatalf("immediate send catalog: checked=%t err=%v", checked, err)
	}
}
