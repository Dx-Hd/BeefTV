package points

import (
	"encoding/json"
	"errors"
	"strings"
	"testing"
)

func TestVideoFramePricingRequiresMatchingRolesAndOperation(t *testing.T) {
	svc := testService(t)
	rate := Rate{ModelKey: "channel::video", Resolution: "720p", PointsPerSecond: 27, APICostMicros: 550000, AllowImageReferences: true, ReferenceRates: []VideoReferenceRate{
		{ReferenceImages: 2, PointsPerSecond: 30, APICostMicros: 600000},
		{FrameRoles: "first,last", Operation: "image_to_video", ReferenceImages: 2, PointsPerSecond: 41, APICostMicros: 830000},
		{FrameRoles: "first,last", Operation: "reference_to_video", ReferenceImages: 2, PointsPerSecond: 42, APICostMicros: 840000},
		{Operation: "reference_to_video", ReferenceImages: 2, PointsPerSecond: 31, APICostMicros: 620000},
	}}
	if _, err := svc.Save(0, []Rate{rate}, "owner"); err != nil {
		t.Fatal(err)
	}
	target := Target{Kind: "video", ModelKey: rate.ModelKey, ReferenceImages: 2, Parameters: map[string]string{"size": "16:9", "vquality": "720p", "seconds": "5", "videoFrameRoles": "first,last", "videoFrameOperation": "image_to_video"}}
	quoted, err := svc.Quote(target)
	if err != nil || quoted.Points != 205 || quoted.APICostMicros != 4150000 || !quoted.AllowImageReferences {
		t.Fatalf("incorrect frame quote: %+v %v", quoted, err)
	}
	target.Parameters["videoFrameOperation"] = "reference_to_video"
	quoted, err = svc.Quote(target)
	if err != nil || quoted.Points != 210 {
		t.Fatalf("incorrect operation quote: %+v %v", quoted, err)
	}
	target.Parameters["videoFrameRoles"] = "first,middle"
	if quoted, err := svc.Quote(target); err != nil || quoted.Points != 135 {
		t.Fatalf("unmatched frame combination did not use the per-second rate: %+v %v", quoted, err)
	}
	delete(target.Parameters, "videoFrameRoles")
	target.Parameters["videoFrameOperation"] = "reference_to_video"
	quoted, err = svc.Quote(target)
	if err != nil || quoted.Points != 155 {
		t.Fatalf("incorrect ordered reference operation quote: %+v %v", quoted, err)
	}
	target.ReferenceImages = 1
	if quoted, err := svc.Quote(target); err != nil || quoted.Points != 135 {
		t.Fatalf("unmatched ordered reference operation did not use the per-second rate: %+v %v", quoted, err)
	}
	target.ReferenceImages = 2
	delete(target.Parameters, "videoFrameOperation")
	quoted, err = svc.Quote(target)
	if err != nil || quoted.Points != 150 {
		t.Fatalf("ordinary reference price changed: %+v %v", quoted, err)
	}
	public, err := svc.PublicRates()
	encoded, marshalErr := json.Marshal(public)
	if err != nil || marshalErr != nil || len(public) != 1 || public[0].ReferenceRates[1].FrameRoles != "first,last" || strings.Contains(string(encoded), "apiCost") || strings.Contains(string(encoded), "830000") {
		t.Fatalf("public frame price leaked cost or lost its role: %s %v %v", encoded, err, marshalErr)
	}
	for _, invalid := range []VideoReferenceRate{
		{FrameRoles: "last,first", Operation: "image_to_video", ReferenceImages: 2},
		{FrameRoles: "first,last", Operation: "image_to_video", ReferenceImages: 1},
		{FrameRoles: "first,last", ReferenceImages: 2},
		{Operation: "image_to_video", ReferenceImages: 2},
	} {
		changed := rate
		changed.ReferenceRates = []VideoReferenceRate{invalid}
		if _, err := svc.Save(1, []Rate{changed}, "owner"); !errors.Is(err, ErrInvalid) {
			t.Fatalf("invalid frame price accepted: %+v %v", invalid, err)
		}
	}
}
