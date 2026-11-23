package team

import (
	"context"
	"io"
	"sync"
	"testing"
	"time"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/operations"
	"infinite-canvas/backend/internal/points"

	"gorm.io/gorm"
)

type gatedUpscaleBinder struct {
	base    *upscaleFixtureBinder
	once    sync.Once
	entered chan struct{}
	release chan struct{}
}

func (b *gatedUpscaleBinder) BindDomain(tx *gorm.DB) operations.Domain {
	return &gatedUpscaleDomain{Domain: b.base.BindDomain(tx), binder: b}
}

type gatedUpscaleDomain struct {
	operations.Domain
	binder *gatedUpscaleBinder
}

func (d *gatedUpscaleDomain) OpenMediaResource(ctx context.Context, userID, resourceID string) (io.ReadCloser, error) {
	reader, err := d.Domain.(operations.MediaSourceOpener).OpenMediaResource(ctx, userID, resourceID)
	if err != nil {
		return nil, err
	}
	return &gatedUpscaleReader{ReadCloser: reader, binder: d.binder}, nil
}

func (d *gatedUpscaleDomain) CreateTeamUpscaleTask(teamID string, input operations.TeamUpscaleTask) (*model.Task, error) {
	return d.Domain.(operations.TeamUpscaleAdmission).CreateTeamUpscaleTask(teamID, input)
}

type gatedUpscaleReader struct {
	io.ReadCloser
	binder *gatedUpscaleBinder
}

func (r *gatedUpscaleReader) Read(p []byte) (int, error) {
	r.binder.once.Do(func() {
		close(r.binder.entered)
		<-r.binder.release
	})
	return r.ReadCloser.Read(p)
}

func TestTeamUpscaleInspectionDoesNotHoldDatabaseConnection(t *testing.T) {
	for _, submit := range []bool{false, true} {
		name := "quote"
		if submit {
			name = "submit"
		}
		t.Run(name, func(t *testing.T) {
			g, _, db, group, _, editor, _, binder := upscaleFixture(t)
			if _, err := points.New(db).SaveUpscaleRates(0, []points.UpscaleRate{upscaleRate(6, 8)}, "owner"); err != nil {
				t.Fatal(err)
			}
			quote, err := g.QuoteUpscale(context.Background(), editor, upscaleTarget())
			if err != nil {
				t.Fatal(err)
			}
			request := UpscaleRequest{UpscaleTarget: upscaleTarget(), OperationID: "held-source", CanvasRevision: quote.CanvasRevision, RateRevision: quote.Pricing.RateRevision, QuoteHash: quote.QuoteHash}
			gate := &gatedUpscaleBinder{base: binder, entered: make(chan struct{}), release: make(chan struct{})}
			g = NewGeneration(db, gate, nil)
			ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
			defer cancel()
			type outcome struct {
				charge model.TeamGenerationCharge
				err    error
			}
			done := make(chan outcome, 1)
			go func() {
				if submit {
					charge, _, err := g.SubmitUpscale(ctx, editor, request)
					done <- outcome{charge: charge, err: err}
				} else {
					_, err := g.QuoteUpscale(ctx, editor, upscaleTarget())
					done <- outcome{err: err}
				}
			}()
			select {
			case <-gate.entered:
			case <-ctx.Done():
				close(gate.release)
				<-done
				t.Fatal("inspection did not start")
			}
			writeCtx, stopWrite := context.WithTimeout(context.Background(), 2*time.Second)
			writeErr := db.WithContext(writeCtx).Model(&model.TeamPointAccount{}).Where("team_id = ?", group.ID).UpdateColumn("balance", gorm.Expr("balance + 1")).Error
			stopWrite()
			close(gate.release)
			result := <-done
			if writeErr != nil {
				t.Fatalf("inspection held the only database connection: %v", writeErr)
			}
			if result.err != nil {
				t.Fatalf("inspection did not complete: %v", result.err)
			}
			if submit {
				binder.data["source"] = nil
				replayed, yes, err := g.SubmitUpscale(context.Background(), editor, request)
				if err != nil || !yes || replayed.ID != result.charge.ID {
					t.Fatalf("original operation did not replay without source: %+v, %v, %v", replayed, yes, err)
				}
			}
		})
	}
}
