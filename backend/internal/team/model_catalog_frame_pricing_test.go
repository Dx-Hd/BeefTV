package team

import (
	"encoding/json"
	"testing"

	"infinite-canvas/backend/internal/modelcatalog"
	"infinite-canvas/backend/internal/points"
)

func TestTeamModelCatalogRequiresMatchingFrameOperation(t *testing.T) {
	if catalogVideoReferenceCountsSupported(CatalogModel{}, points.Target{ReferenceImages: 2, Parameters: map[string]string{"videoFrameRoles": "first,last", "videoFrameOperation": "image_to_video"}}) {
		t.Fatal("unknown capabilities accepted for a frame price")
	}
	version := "fixture-version"
	minimum := 2
	for _, tc := range []struct {
		name, operation string
		versioned       bool
		listed          bool
	}{
		{name: "declared operation", operation: "image_to_video", versioned: true, listed: true},
		{name: "different operation", operation: "reference_to_video", versioned: true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			service, db, group, owner := fixture(t)
			_, token := catalogViewer(t, service, group.ID, owner, "viewer")
			rate := points.Rate{ModelKey: "beeftv::fixture-video", Resolution: "720p", PointsPerSecond: 3, ReferenceRates: []points.VideoReferenceRate{{FrameRoles: "first,last", Operation: "image_to_video", ReferenceImages: 2, PointsPerSecond: 5}}}
			if _, err := points.New(db).Save(0, []points.Rate{rate}, "owner"); err != nil {
				t.Fatal(err)
			}
			profile := modelcatalog.DefaultModelCapabilityConfigForModel("openai-videos", "fixture-video")
			profile.Video.References.MaxImages = 2
			profile.Video.Operations, profile.Video.DefaultOperation = []string{tc.operation}, tc.operation
			profile.Video.OperationReferences = map[string]modelcatalog.VideoOperationReferences{tc.operation: {MinImages: &minimum}}
			raw, _ := json.Marshal(profile)
			var fields map[string]any
			if err := json.Unmarshal(raw, &fields); err != nil {
				t.Fatal(err)
			}
			item := modelcatalog.PublicChannelModel{ModelKey: "fixture-video", Capability: "video", Available: true, CapabilityConfig: fields}
			if tc.versioned {
				item.VideoCapabilitiesVersion = &version
			}
			catalog := modelcatalog.NewCatalogResponse(modelcatalog.CatalogSourceSystem, nil, []modelcatalog.PublicChannelCatalog{{ID: "beeftv", Models: []modelcatalog.PublicChannelModel{item}}})
			result, err := NewGeneration(db, catalogFixtureBinder{domain: &catalogFixtureDomain{catalog: &catalog}}, nil).ModelCatalog(token, group.ID)
			if err != nil || (len(result.Models) == 1) != tc.listed {
				t.Fatalf("catalog = %+v, error = %v, listed = %t", result, err, tc.listed)
			}
		})
	}
}
