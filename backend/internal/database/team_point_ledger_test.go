package database

import (
	"infinite-canvas/backend/internal/model"
	"path/filepath"
	"testing"
)

func TestTeamPointLedgerMigrationLinksOnlyProvenHistory(t *testing.T) {
	db, err := Open(Config{Driver: "sqlite", DSN: filepath.Join(t.TempDir(), "old.db")})
	if err != nil {
		t.Fatal(err)
	}
	conn, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := conn.Close(); err != nil {
			t.Error(err)
		}
	})
	// This database contains the columns present in v58, before the ledger links existed.
	statements := []string{
		"CREATE TABLE dxtv_team_point_events(id TEXT PRIMARY KEY, team_id TEXT, operation_id TEXT, kind TEXT, note TEXT, created_at DATETIME)",
		"CREATE TABLE dxtv_team_generation_charges(id TEXT PRIMARY KEY, team_id TEXT, member_id TEXT)",
		"CREATE TABLE dxtv_team_members(id TEXT PRIMARY KEY, team_id TEXT)",
		"INSERT INTO dxtv_team_generation_charges VALUES ('charge-a','a','member-a')",
		"INSERT INTO dxtv_team_members VALUES ('member-a','a')",
		`INSERT INTO dxtv_team_point_events VALUES
        ('reserve','a','generation-reserve:charge-a','reserve','','2026-01-01'),
        ('refund','a','generation-manual:charge-a','refunded','','2026-01-01'),
        ('settle','a','generation-settled:charge-a','settled','','2026-01-01'),
        ('cap','a','member-limit:cap','limit','成员 member-a 的累计生成积分上限设为 4','2026-01-01'),
        ('foreign','b','generation-settled:charge-a','settled','','2026-01-01'),
        ('unrelated','a','some-action:charge-a','reserve','','2026-01-01')`,
	}
	for _, statement := range statements {
		if err := db.Exec(statement).Error; err != nil {
			t.Fatal(err)
		}
	}
	if err := db.Transaction(migrateTeamPointLedger); err != nil {
		t.Fatal(err)
	}
	var rows []model.TeamPointEvent
	if err := db.Find(&rows).Error; err != nil || len(rows) != 6 {
		t.Fatalf("records %d: %v", len(rows), err)
	}
	for _, row := range rows {
		member, charge := "", ""
		switch row.ID {
		case "reserve", "refund", "settle":
			member, charge = "member-a", "charge-a"
		case "cap":
			member = "member-a"
		}
		if row.MemberID != member || row.ChargeID != charge || row.SourceEventID != "" || row.CorrectedTotal != nil {
			t.Fatalf("unexpected historical relationship: %+v", row)
		}
	}
}
