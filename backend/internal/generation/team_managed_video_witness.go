package generation

import (
	"context"

	"infinite-canvas/backend/internal/model"
)

type teamManagedVideoWitnessKey struct{}

type teamManagedVideoWitness struct {
	fingerprint string
}

type teamManagedChargeFingerprintKey struct{}

// TeamManagedChargeFingerprint returns the price binding checked before a
// managed request was uploaded. The send fence must claim that same binding.
func TeamManagedChargeFingerprint(ctx context.Context) string {
	fingerprint, _ := ctx.Value(teamManagedChargeFingerprintKey{}).(string)
	return fingerprint
}

func recordTeamManagedVideoWitness(ctx context.Context, charge *model.TeamGenerationCharge) {
	if witness, ok := ctx.Value(teamManagedVideoWitnessKey{}).(*teamManagedVideoWitness); ok && witness != nil && charge != nil {
		witness.fingerprint = model.TeamGenerationChargeFingerprint(*charge)
	}
}
