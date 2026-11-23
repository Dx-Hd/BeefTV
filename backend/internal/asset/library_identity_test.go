package asset

import (
	"encoding/json"
	"testing"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"
)

func TestLibraryWritesRejectForeignPrimaryVersions(t *testing.T) {
	for _, operation := range []string{"upsert", "replace", "prepared"} {
		t.Run(operation, func(t *testing.T) {
			lib, db := newLibraryFixture(t)
			if err := db.AutoMigrate(&model.AssetVersion{}); err != nil {
				t.Fatal(err)
			}
			payload := func(id, title, version string) json.RawMessage {
				t.Helper()
				raw, err := json.Marshal(testLibraryAssetPayload("entity", map[string]any{"id": id, "title": title, "category": "character", "primaryVersionId": version}))
				if err != nil {
					t.Fatal(err)
				}
				return raw
			}
			if _, err := lib.UpsertUserAsset("owner", payload("character", "初始", "")); err != nil {
				t.Fatal(err)
			}
			versions := []model.AssetVersion{
				{ID: "own-version", AssetID: "character", Version: 1},
				{ID: "other-version", AssetID: "other-character", Version: 1},
				{ID: "orphan-version", AssetID: "absent-character", Version: 1},
			}
			if err := db.Create(&versions).Error; err != nil {
				t.Fatal(err)
			}
			write := func(raw json.RawMessage) error {
				switch operation {
				case "replace":
					_, err := lib.ReplaceUserAssets("owner", AssetsSyncRequest{Assets: []json.RawMessage{raw}})
					return err
				case "prepared":
					item, err := AssetFromJSON("owner", raw)
					if err != nil {
						return err
					}
					return lib.repo.Transaction(func(tx *repository.Repository) error {
						_, err := lib.WithRepository(tx).PersistPreparedAssets("owner", []model.Asset{item})
						return err
					})
				default:
					_, err := lib.UpsertUserAsset("owner", raw)
					return err
				}
			}
			if err := write(payload("character", "有效", " own-version ")); err != nil {
				t.Fatal(err)
			}
			for _, raw := range []json.RawMessage{
				payload("character", "错误", "other-version"),
				payload("character", "错误", "missing-version"),
				payload("absent-character", "错误", "orphan-version"),
			} {
				if err := write(raw); err == nil {
					t.Fatalf("invalid primary version accepted: %s", raw)
				}
			}
			var stored []model.Asset
			if err := db.Where("user_id = ?", "owner").Find(&stored).Error; err != nil || len(stored) != 1 {
				t.Fatalf("rejected write changed assets: %+v %v", stored, err)
			}
			var document struct {
				PrimaryVersionID string `json:"primaryVersionId"`
			}
			if err := json.Unmarshal([]byte(stored[0].PayloadJSON), &document); err != nil || stored[0].Title != "有效" || stored[0].PrimaryVersionID != "own-version" || document.PrimaryVersionID != "own-version" {
				t.Fatalf("stored asset changed: %+v %v", stored[0], err)
			}
		})
	}
}

func TestLibraryWritesCanonicalDocumentIdentity(t *testing.T) {
	for _, operation := range []string{"upsert", "replace"} {
		for _, inputID := range []string{"missing", "", " \t ", "  asset-id \n", "asset-id"} {
			t.Run(operation+"/"+inputID, func(t *testing.T) {
				lib, db := newLibraryFixture(t)
				payload := testLibraryAssetPayload("text", map[string]any{
					"id":        inputID,
					"metadata":  json.RawMessage(`{"favorite":true,"extension":{"integer":9007199254740993}}`),
					"extension": json.RawMessage(`{"nested":[null,"kept",9007199254740993]}`),
				})
				if inputID == "missing" {
					delete(payload, "id")
				}
				raw, err := json.Marshal(payload)
				if err != nil {
					t.Fatal(err)
				}
				var responseID string
				if operation == "upsert" {
					result, err := lib.UpsertUserAsset("owner", raw)
					if err != nil {
						t.Fatal(err)
					}
					responseID = result.ID
				} else {
					result, err := lib.ReplaceUserAssets("owner", AssetsSyncRequest{Assets: []json.RawMessage{raw}})
					if err != nil || len(result) != 1 {
						t.Fatalf("replace: %v %s", err, result)
					}
					var document struct {
						ID string `json:"id"`
					}
					if err := json.Unmarshal(result[0], &document); err != nil {
						t.Fatal(err)
					}
					responseID = document.ID
				}
				var stored model.Asset
				if err := db.Where("user_id = ?", "owner").First(&stored).Error; err != nil {
					t.Fatal(err)
				}
				var document map[string]json.RawMessage
				if err := json.Unmarshal([]byte(stored.PayloadJSON), &document); err != nil {
					t.Fatal(err)
				}
				var documentID string
				if err := json.Unmarshal(document["id"], &documentID); err != nil {
					t.Fatal(err)
				}
				if stored.ID == "" || stored.ID != documentID || stored.ID != responseID {
					t.Fatalf("identity mismatch: db=%q document=%q response=%q", stored.ID, documentID, responseID)
				}
				if (inputID == "asset-id" || inputID == "  asset-id \n") && stored.ID != "asset-id" {
					t.Fatalf("ID not normalized: %q", stored.ID)
				}
				for _, field := range []string{"metadata", "extension"} {
					if string(document[field]) != string(payload[field].(json.RawMessage)) {
						t.Fatalf("extension changed: %s = %s", field, document[field])
					}
				}
				page, err := lib.UserAssetsPage("owner", 1, 40, UserAssetPageFilter{Favorite: true})
				if err != nil || page.Total != 1 || page.FavoriteTotal != 1 {
					t.Fatalf("favorite lost after write: %#v %v", page, err)
				}
				// A client saving the returned document updates the same database row.
				if _, err := lib.UpsertUserAsset("owner", json.RawMessage(stored.PayloadJSON)); err != nil {
					t.Fatal(err)
				}
				var count int64
				if err := db.Model(&model.Asset{}).Count(&count).Error; err != nil || count != 1 {
					t.Fatalf("roundtrip duplicated asset: %d %v", count, err)
				}
			})
		}
	}
}
