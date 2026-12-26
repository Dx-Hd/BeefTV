package main

import (
	"bytes"
	"os"
	"path/filepath"
	"testing"

	"infinite-canvas/backend/internal/database"
)

func currentFile(t *testing.T, name string, modify string) string {
	t.Helper()
	path := filepath.Join(t.TempDir(), name)
	db, err := database.Open(database.Config{DSN: path})
	if err != nil {
		t.Fatal(err)
	}
	if err = database.ConfigurePool(db); err != nil {
		t.Fatal(err)
	}
	raw, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	defer raw.Close()
	if err = database.MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	if modify != "" {
		if err = db.Exec(modify).Error; err != nil {
			t.Fatal(err)
		}
	}
	return path
}

func contents(t *testing.T, path string) []byte {
	t.Helper()
	b, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	return b
}

func TestOnlyVerifiedCopiesArePublished(t *testing.T) {
	src := currentFile(t, "历史数据库.db", "ALTER TABLE tasks ADD COLUMN branch_specific TEXT; INSERT INTO tasks(id,user_id,status,branch_specific) VALUES('t','w','failed','preserve')")
	baseline := contents(t, src)
	dst := filepath.Join(t.TempDir(), "工作区 copy.db")
	inspect, err := run([]string{"--inspect", "--source", src})
	if err != nil || !inspect.Before.Ready || inspect.Before.Tables["tasks"].Rows != 1 {
		t.Fatalf("inspect failed: %v", err)
	}
	result, err := run([]string{"--source", src, "--output", dst})
	if err != nil || !result.After.Ready || result.After.Tables["tasks"].Digest != inspect.Before.Tables["tasks"].Digest {
		t.Fatalf("copy failed: %v", err)
	}
	initial := contents(t, dst)
	for _, target := range []string{src, dst} {
		if _, err = run([]string{"--source", src, "--output", target}); err == nil {
			t.Fatal("existing destination overwritten")
		}
	}
	if !bytes.Equal(initial, contents(t, dst)) || !bytes.Equal(baseline, contents(t, src)) {
		t.Fatal("existing file changed")
	}
}

func TestRefuseSidecarsAndAbortedMigration(t *testing.T) {
	// This deliberately injects a failure in ledger recording, after a migration
	// has modified its private copy. Published migrations themselves are unchanged.
	src := currentFile(t, "stopped.db", "DELETE FROM local_schema_migrations WHERE version=59; CREATE TRIGGER fail BEFORE INSERT ON local_schema_migrations BEGIN SELECT RAISE(ABORT,'sensitive SQL detail'); END")
	base := contents(t, src)
	temp := t.TempDir()
	dst := filepath.Join(temp, "candidate.db")
	_, err := run([]string{"--source", src, "--output", dst})
	if err == nil || bytes.Contains([]byte(err.Error()), []byte("sensitive SQL detail")) {
		t.Fatal("unverified copy or sensitive error")
	}
	list, err := os.ReadDir(temp)
	if err != nil || len(list) != 0 || !bytes.Equal(base, contents(t, src)) {
		t.Fatal("failed migration left a candidate or wrote to source")
	}
	if err = os.WriteFile(src+"-wal", []byte("incomplete"), 0600); err != nil {
		t.Fatal(err)
	}
	if _, err = run([]string{"--inspect", "--source", src}); err == nil {
		t.Fatal("cold preflight ignored sidecar")
	}
}

func TestNeverTreatUnrelatedDatabaseAsLocal(t *testing.T) {
	src := filepath.Join(t.TempDir(), "unknown.db")
	db, err := database.Open(database.Config{DSN: src})
	if err != nil {
		t.Fatal(err)
	}
	if err = db.Exec("CREATE TABLE projects(id TEXT)").Error; err != nil {
		t.Fatal(err)
	}
	raw, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	raw.Close()
	before := contents(t, src)
	report, err := run([]string{"--source", src, "--output", filepath.Join(t.TempDir(), "blocked.db")})
	if err == nil || report.Before == nil || report.Before.Kind != "ambiguous" || !bytes.Equal(before, contents(t, src)) {
		t.Fatal("unidentified database must be rejected without writes")
	}
}
