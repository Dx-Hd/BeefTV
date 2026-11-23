package model

import "testing"

func TestTeamVideoFirstFrameSnapshotBindsIdentityRoleAndOrder(t *testing.T) {
	refs := []TeamVideoFirstFrameReference{
		{NodeID: "image-a", Kind: "image", StorageKey: "resource:one"},
		{NodeID: "video-a", Kind: "video", StorageKey: "resource:video"},
		{NodeID: "image-b", Kind: "image", StorageKey: "resource:two"},
	}
	snapshot, err := TeamVideoFirstFrameSnapshot("image-b", refs)
	if err != nil || snapshot == "" {
		t.Fatalf("valid snapshot: %q %v", snapshot, err)
	}
	grouped := []TeamVideoFirstFrameReference{refs[0], refs[2], refs[1]}
	if got, err := TeamVideoFirstFrameSnapshot("image-b", grouped); err != nil || got != snapshot {
		t.Fatalf("grouping changed per-kind order: %q %v", got, err)
	}
	for name, change := range map[string]func([]TeamVideoFirstFrameReference) (string, []TeamVideoFirstFrameReference){
		"first frame": func(r []TeamVideoFirstFrameReference) (string, []TeamVideoFirstFrameReference) { return "image-a", r },
		"reference order": func(r []TeamVideoFirstFrameReference) (string, []TeamVideoFirstFrameReference) {
			r[0], r[2] = r[2], r[0]
			return "image-b", r
		},
		"node identity": func(r []TeamVideoFirstFrameReference) (string, []TeamVideoFirstFrameReference) {
			r[0].NodeID = "another"
			return "image-b", r
		},
		"resource": func(r []TeamVideoFirstFrameReference) (string, []TeamVideoFirstFrameReference) {
			r[2].StorageKey = "resource:changed"
			return "image-b", r
		},
	} {
		t.Run(name, func(t *testing.T) {
			frame, changed := change(append([]TeamVideoFirstFrameReference(nil), refs...))
			got, err := TeamVideoFirstFrameSnapshot(frame, changed)
			if err != nil || got == snapshot {
				t.Fatalf("changed input was not bound: %q %v", got, err)
			}
		})
	}
}

func TestTeamVideoFirstFrameSnapshotRejectsAmbiguousReferences(t *testing.T) {
	valid := TeamVideoFirstFrameReference{NodeID: "frame", Kind: "image", StorageKey: "resource:frame"}
	for name, refs := range map[string][]TeamVideoFirstFrameReference{
		"missing":           {},
		"wrong frame":       {{NodeID: "other", Kind: "image", StorageKey: "resource:frame"}},
		"wrong kind":        {{NodeID: "frame", Kind: "video", StorageKey: "resource:frame"}},
		"duplicate node":    {valid, valid},
		"external resource": {{NodeID: "frame", Kind: "image", StorageKey: "https://fixture.invalid/frame"}},
		"empty resource":    {{NodeID: "frame", Kind: "image", StorageKey: "resource:"}},
		"unsupported kind":  {valid, {NodeID: "other", Kind: "text", StorageKey: "resource:other"}},
	} {
		t.Run(name, func(t *testing.T) {
			if snapshot, err := TeamVideoFirstFrameSnapshot("frame", refs); err == nil || snapshot != "" {
				t.Fatalf("ambiguous references accepted: %q %v", snapshot, err)
			}
		})
	}
}
