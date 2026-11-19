package handler

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/database"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"
	"infinite-canvas/backend/internal/team"

	"gorm.io/gorm"
)

type recoveryFixtureStage struct {
	AttemptID    string `json:"attemptId"`
	Protocol     string `json:"protocol"`
	LockIdentity string `json:"lockIdentity"`
	RootIdentity string `json:"rootIdentity"`
	Items        []struct {
		Resource     model.Resource `json:"resource"`
		Identity     string         `json:"identity"`
		Reserved     bool           `json:"reserved"`
		Created      bool           `json:"created"`
		FileIdentity string         `json:"fileIdentity"`
	} `json:"items"`
}

func importRecoveryDatabase(t *testing.T, dir string) *gorm.DB {
	t.Helper()
	db, err := database.Open(database.Config{Driver: "sqlite", DSN: filepath.Join(dir, "team.db") + "?_busy_timeout=5000&_journal_mode=WAL"})
	if err != nil {
		t.Fatal(err)
	}
	if err := database.ConfigurePool(db); err != nil {
		t.Fatal(err)
	}
	return db
}

func importRecoveryChild(t *testing.T, mode string) {
	dir := os.Getenv("BEEFTV_IMPORT_RECOVERY_DIR")
	token := os.Getenv("BEEFTV_IMPORT_RECOVERY_TOKEN")
	archive, err := os.ReadFile(filepath.Join(dir, "fixture.zip"))
	if err != nil {
		t.Fatal(err)
	}
	db := importRecoveryDatabase(t, dir)
	service := app.NewLocal(repository.New(db), dir)
	workspace := team.NewCanvasWorkspace(db, service.CanvasService(), service.ResourceService(), service)
	seenAll := false
	if err := db.Callback().Create().Before("gorm:create").Register("fixture-import-reserve-crash", func(tx *gorm.DB) {
		if mode == "pre-reserve" && tx.Statement.Table == "user_daily_upload_usages" {
			os.Exit(91)
		}
	}); err != nil {
		t.Fatal(err)
	}
	err = db.Callback().Update().Before("gorm:update").Register("fixture-canvas-import-crash", func(tx *gorm.DB) {
		if tx.Statement.Table != "team_canvas_imports" {
			return
		}
		values, ok := tx.Statement.Dest.(map[string]interface{})
		if !ok {
			return
		}
		value, ok := values["staging_json"].(string)
		if !ok {
			return
		}
		var stages []recoveryFixtureStage
		if json.Unmarshal([]byte(value), &stages) != nil {
			return
		}
		anyCreated, anyReserved, allCreated := false, false, len(stages) == 1 && len(stages[0].Items) > 0
		for _, stage := range stages {
			for _, item := range stage.Items {
				anyCreated = anyCreated || item.Created
				anyReserved = anyReserved || item.Reserved
				allCreated = allCreated && item.Created && item.Reserved
			}
		}
		trigger := (mode == "unconfirmed-file" && anyCreated) || (mode == "unconfirmed-reservation" && anyReserved)
		if allCreated && seenAll && (mode == "staged" || mode == "live" || mode == "partial" || mode == "missing" || mode == "foreign" || mode == "foreign-alias" || mode == "hardlink" || mode == "reference" || mode == "modified" || mode == "replacement" || mode == "root-mismatch" || mode == "lock-mismatch" || mode == "legacy") {
			trigger = true
		}
		if allCreated {
			seenAll = true
		}
		if (mode == "committed" || mode == "corrupt-committed") && seenAll && len(stages) == 0 {
			trigger = true
		}
		if trigger {
			if mode == "live" {
				_, _ = fmt.Fprintln(os.Stdout, "IMPORT_STAGED")
				_, _ = io.ReadFull(os.Stdin, make([]byte, 1))
			}
			os.Exit(91)
		}
	})
	if err != nil {
		t.Fatal(err)
	}
	_, err = workspace.ImportCanvasArchive(token, "crash-op", archive)
	t.Fatalf("crash point not reached: %v", err)
}

func TestTeamCanvasImportProcessRecovery(t *testing.T) {
	if mode := os.Getenv("BEEFTV_IMPORT_RECOVERY_MODE"); mode != "" {
		importRecoveryChild(t, mode)
		return
	}
	for _, mode := range []string{"pre-reserve", "unconfirmed-reservation", "staged", "committed", "corrupt-committed", "live", "partial", "missing", "unconfirmed-file", "foreign", "foreign-alias", "hardlink", "reference", "modified", "replacement", "root-mismatch", "lock-mismatch", "legacy"} {
		t.Run(mode, func(t *testing.T) {
			dir := t.TempDir()
			db := importRecoveryDatabase(t, dir)
			if err := database.MigrateLocalSchema(db); err != nil {
				t.Fatal(err)
			}
			if err := db.Create(&model.Workspace{ID: "owner", Name: "owner"}).Error; err != nil {
				t.Fatal(err)
			}
			members := team.New(db)
			owner := team.Principal{WorkspaceID: "owner"}
			group, err := members.Create("owner", "first")
			if err != nil {
				t.Fatal(err)
			}
			other, err := members.Create("owner", "second")
			if err != nil {
				t.Fatal(err)
			}
			join := func(teamID, name, role string) (model.TeamMember, string) {
				t.Helper()
				_, invitation, err := members.Invite(teamID, owner, role, time.Now().Add(time.Hour))
				if err != nil {
					t.Fatal(err)
				}
				member, token, err := members.Join(invitation, name, name, "a-secure-passphrase")
				if err != nil {
					t.Fatal(err)
				}
				return member, token
			}
			member, token := join(group.ID, "editor", team.RoleEditor)
			_, viewer := join(group.ID, "viewer", team.RoleViewer)
			_, outsider := join(other.ID, "outsider", team.RoleEditor)
			archive, _ := canvasImportFixtureZIP(t)
			if err := os.WriteFile(filepath.Join(dir, "fixture.zip"), archive, 0o600); err != nil {
				t.Fatal(err)
			}
			conn, err := db.DB()
			if err != nil {
				t.Fatal(err)
			}
			if err := conn.Close(); err != nil {
				t.Fatal(err)
			}
			binary, err := os.Executable()
			if err != nil {
				t.Fatal(err)
			}
			ctx, cancel := context.WithTimeout(context.Background(), 45*time.Second)
			defer cancel()
			child := exec.CommandContext(ctx, binary, "-test.run=^TestTeamCanvasImportProcessRecovery$")
			child.Env = []string{"SystemRoot=" + os.Getenv("SystemRoot"), "PATH=" + os.Getenv("PATH"), "TEMP=" + dir, "TMP=" + dir, "BEEFTV_IMPORT_RECOVERY_MODE=" + mode, "BEEFTV_IMPORT_RECOVERY_DIR=" + dir, "BEEFTV_IMPORT_RECOVERY_TOKEN=" + token}
			var stdin io.WriteCloser
			if mode == "live" {
				stdout, err := child.StdoutPipe()
				if err != nil {
					t.Fatal(err)
				}
				stdin, err = child.StdinPipe()
				if err != nil {
					t.Fatal(err)
				}
				if err := child.Start(); err != nil {
					t.Fatal(err)
				}
				scanner := bufio.NewScanner(stdout)
				ready := false
				for scanner.Scan() {
					if scanner.Text() == "IMPORT_STAGED" {
						ready = true
						break
					}
				}
				if !ready {
					t.Fatal("child did not reach staged checkpoint")
				}
			} else {
				output, err := child.CombinedOutput()
				if exit, ok := err.(*exec.ExitError); !ok || exit.ExitCode() != 91 {
					t.Fatalf("child did not crash at checkpoint: %v\n%s", err, output)
				}
			}
			db = importRecoveryDatabase(t, dir)
			conn, err = db.DB()
			if err != nil {
				t.Fatal(err)
			}
			defer conn.Close()
			var row model.TeamCanvasImport
			if err := db.Where("team_id = ? AND member_id = ? AND operation_id = ?", group.ID, member.ID, "crash-op").First(&row).Error; err != nil {
				t.Fatal(err)
			}
			var stages []recoveryFixtureStage
			if err := json.Unmarshal([]byte(row.StagingJSON), &stages); err != nil || len(stages) != 1 || stages[0].Protocol != "os-lock-v1" {
				t.Fatalf("staging journal invalid: %s %v", row.StagingJSON, err)
			}
			item := stages[0].Items[0]
			oldPath := filepath.Join(dir, "resources", filepath.FromSlash(item.Resource.ObjectKey))
			original, err := os.ReadFile(oldPath)
			if mode == "pre-reserve" || mode == "unconfirmed-reservation" {
				if !os.IsNotExist(err) {
					t.Fatalf("unexpected pre-write file: %v", err)
				}
			} else if err != nil {
				t.Fatal(err)
			}
			if mode == "foreign" {
				if err := db.Create(&model.Resource{ID: "foreign-resource", UserID: other.ID, Provider: "LOCAL", ObjectKey: item.Resource.ObjectKey, Status: model.ResourceStatusReady}).Error; err != nil {
					t.Fatal(err)
				}
			}
			if mode == "foreign-alias" {
				dir, base := filepath.Split(filepath.FromSlash(item.Resource.ObjectKey))
				alias := filepath.ToSlash(dir) + "extra/../" + base
				if err := db.Create(&model.Resource{ID: "foreign-alias", UserID: other.ID, Provider: "local", ObjectKey: alias, Status: model.ResourceStatusReady}).Error; err != nil {
					t.Fatal(err)
				}
			}
			if mode == "hardlink" {
				if err := os.Link(oldPath, oldPath+".linked"); err != nil {
					t.Skipf("filesystem does not support test hardlinks: %v", err)
				}
				if err := db.Create(&model.Resource{ID: "foreign-hardlink", UserID: other.ID, Provider: "local", ObjectKey: item.Resource.ObjectKey + ".linked", Status: model.ResourceStatusReady}).Error; err != nil {
					t.Fatal(err)
				}
			}
			if mode == "reference" {
				document, _ := json.Marshal(map[string]any{"data": map[string]any{"storageKey": "resource:" + item.Resource.ID}})
				if err := db.Create(&model.Asset{ID: "existing-reference", UserID: group.ID, Kind: "image", Title: "existing", PayloadJSON: string(document)}).Error; err != nil {
					t.Fatal(err)
				}
			}
			if mode == "modified" {
				original = []byte("another writer's bytes")
				if err := os.WriteFile(oldPath, original, 0o600); err != nil {
					t.Fatal(err)
				}
			}
			if mode == "partial" {
				original = original[:len(original)/2]
				if err := os.WriteFile(oldPath, original, 0o600); err != nil {
					t.Fatal(err)
				}
			}
			if mode == "missing" {
				if err := os.Remove(oldPath); err != nil {
					t.Fatal(err)
				}
			}
			if mode == "replacement" {
				replacement, err := os.CreateTemp(filepath.Dir(oldPath), "replacement-")
				if err != nil {
					t.Fatal(err)
				}
				if _, err := replacement.Write(original); err != nil {
					t.Fatal(err)
				}
				if err := replacement.Close(); err != nil {
					t.Fatal(err)
				}
				if err := os.Remove(oldPath); err != nil {
					t.Fatal(err)
				}
				if err := os.Rename(replacement.Name(), oldPath); err != nil {
					t.Fatal(err)
				}
			}
			if mode == "legacy" || mode == "root-mismatch" || mode == "lock-mismatch" {
				var records []map[string]any
				if err := json.Unmarshal([]byte(row.StagingJSON), &records); err != nil {
					t.Fatal(err)
				}
				switch mode {
				case "legacy":
					delete(records[0], "protocol")
				case "root-mismatch":
					records[0]["rootIdentity"] = "other-root"
				case "lock-mismatch":
					records[0]["lockIdentity"] = "other-lock"
				}
				encoded, _ := json.Marshal(records)
				if err := db.Model(&row).UpdateColumn("staging_json", string(encoded)).Error; err != nil {
					t.Fatal(err)
				}
			}
			if mode == "corrupt-committed" {
				if err := db.Model(&row).UpdateColumn("staging_json", "invalid-json").Error; err != nil {
					t.Fatal(err)
				}
			}
			service := app.NewLocal(repository.New(db), dir)
			defer service.Close()
			workspace := team.NewCanvasWorkspace(db, service.CanvasService(), service.ResourceService(), service)
			if mode != "committed" && mode != "corrupt-committed" && mode != "pre-reserve" {
				var held int64
				if err := db.Model(&model.UserUploadReservation{}).Where("user_id = ? AND identity = ?", group.ID, item.Identity).Count(&held).Error; err != nil || held != 1 {
					t.Fatalf("staging reservation was released: mode=%s count=%d err=%v", mode, held, err)
				}
			}
			if mode == "live" {
				if _, err := workspace.ImportCanvasArchive(token, "crash-op", archive); err == nil {
					t.Fatal("concurrent import acquired an active operation lock")
				}
				if body, err := os.ReadFile(oldPath); err != nil || !bytes.Equal(body, original) {
					t.Fatalf("live file changed: %v", err)
				}
				_, _ = stdin.Write([]byte{1})
				_ = stdin.Close()
				if err := child.Wait(); err == nil {
					t.Fatal("child did not exit abnormally")
				}
			}
			if _, err := workspace.ImportCanvasArchive(viewer, "viewer-op", archive); err == nil {
				t.Fatal("viewer imported")
			}
			if _, err := workspace.CanvasImportStatus(outsider, "crash-op"); err == nil {
				t.Fatal("other team read original operation")
			}
			result, err := workspace.ImportCanvasArchive(token, "crash-op", archive)
			if err != nil || result.Status != "committed" || len(result.ProjectIDs) != 1 {
				t.Fatalf("retry: %+v %v", result, err)
			}
			if mode == "committed" || mode == "corrupt-committed" {
				var originalReceipt team.CanvasImportResult
				if err := json.Unmarshal([]byte(row.ResultJSON), &originalReceipt); err != nil || fmt.Sprint(result) != fmt.Sprint(originalReceipt) {
					t.Fatalf("committed receipt changed: %+v %+v %v", originalReceipt, result, err)
				}
			}
			if _, err := workspace.ImportCanvasArchive(token, "crash-op", append(append([]byte(nil), archive...), 0)); err == nil {
				t.Fatal("different archive reused the operation")
			}
			replay, err := workspace.ImportCanvasArchive(token, "crash-op", archive)
			if err != nil || fmt.Sprint(result) != fmt.Sprint(replay) {
				t.Fatalf("receipt changed: %+v %+v %v", result, replay, err)
			}
			var canvases int64
			if err := db.Model(&model.CanvasProject{}).Where("user_id = ?", group.ID).Count(&canvases).Error; err != nil || canvases != 1 {
				t.Fatalf("canvas count=%d err=%v", canvases, err)
			}
			if mode == "pre-reserve" || mode == "staged" || mode == "live" || mode == "missing" {
				if _, err := os.Stat(oldPath); !os.IsNotExist(err) {
					t.Fatalf("recoverable file remains: %v", err)
				}
				var held int64
				if err := db.Model(&model.UserUploadReservation{}).Where("user_id = ? AND identity = ?", group.ID, item.Identity).Count(&held).Error; err != nil || held != 0 {
					t.Fatalf("recovered quota remains: count=%d err=%v", held, err)
				}
			} else if mode == "unconfirmed-reservation" {
				if _, err := os.Stat(oldPath); !os.IsNotExist(err) {
					t.Fatalf("unexpected unconfirmed reservation file: %v", err)
				}
				var held int64
				if err := db.Model(&model.UserUploadReservation{}).Where("user_id = ? AND identity = ?", group.ID, item.Identity).Count(&held).Error; err != nil || held != 1 {
					t.Fatalf("unconfirmed reservation was released: count=%d err=%v", held, err)
				}
			} else if mode == "partial" || mode == "foreign" || mode == "foreign-alias" || mode == "hardlink" || mode == "reference" || mode == "modified" || mode == "replacement" || mode == "root-mismatch" || mode == "lock-mismatch" || mode == "legacy" || mode == "unconfirmed-file" || mode == "committed" || mode == "corrupt-committed" {
				if body, err := os.ReadFile(oldPath); err != nil || !bytes.Equal(body, original) {
					t.Fatalf("protected file changed: mode=%s err=%v", mode, err)
				}
				if mode != "committed" && mode != "corrupt-committed" {
					var held int64
					if err := db.Model(&model.UserUploadReservation{}).Where("user_id = ? AND identity = ?", group.ID, item.Identity).Count(&held).Error; err != nil || held != 1 {
						t.Fatalf("uncertain quota not preserved: mode=%s count=%d err=%v", mode, held, err)
					}
				}
			}
			if mode == "pre-reserve" || mode == "staged" || mode == "live" || mode == "missing" || mode == "committed" {
				var uploaded, readyBytes int64
				day := time.Now().UTC().Format("2006-01-02")
				if err := db.Model(&model.UserDailyUploadUsage{}).Where("user_id = ? AND day = ?", group.ID, day).Select("COALESCE(SUM(bytes), 0)").Scan(&uploaded).Error; err != nil {
					t.Fatal(err)
				}
				if err := db.Model(&model.Resource{}).Where("user_id = ? AND status = ?", group.ID, model.ResourceStatusReady).Select("COALESCE(SUM(size), 0)").Scan(&readyBytes).Error; err != nil {
					t.Fatal(err)
				}
				if uploaded != readyBytes || uploaded == 0 {
					t.Fatalf("upload quota differs from committed resources: uploaded=%d ready=%d", uploaded, readyBytes)
				}
			}
			if err := db.Where("id = ?", row.ID).First(&row).Error; err != nil {
				t.Fatal(err)
			}
			clean := mode == "pre-reserve" || mode == "staged" || mode == "live" || mode == "missing" || mode == "committed"
			if clean && strings.TrimSpace(row.StagingJSON) != "[]" {
				t.Fatalf("recoverable journal remains: %s", row.StagingJSON)
			}
			status, err := workspace.CanvasImportStatus(token, "crash-op")
			if err != nil || status.Status != "committed" || status.HasStaging != !clean || fmt.Sprint(status.ProjectIDs) != fmt.Sprint(result.ProjectIDs) {
				t.Fatalf("status does not report remaining staging: %+v clean=%v err=%v", status, clean, err)
			}
		})
	}
}
