package database

import "gorm.io/gorm"

func migrateTeamPointLedger(tx *gorm.DB) error {
	const events = "dxtv_team_point_events"
	for _, column := range []string{"member_id", "charge_id", "source_event_id"} {
		if err := ensureSQLiteColumn(tx, events, column, "TEXT NOT NULL DEFAULT ''"); err != nil {
			return err
		}
	}
	if err := ensureSQLiteColumn(tx, events, "corrected_total", "INTEGER"); err != nil {
		return err
	}
	// Historical generation receipts use the charge ID after the operation prefix.
	statements := []string{
		`UPDATE dxtv_team_point_events AS e SET (charge_id, member_id) = (c.id, c.member_id)
		FROM dxtv_team_generation_charges AS c
		WHERE c.team_id=e.team_id AND c.id=substr(e.operation_id,instr(e.operation_id,':')+1) AND
		((e.kind='reserve' AND e.operation_id='generation-reserve:'||c.id) OR
		(e.kind IN ('settled','refunded') AND (e.operation_id='generation-'||e.kind||':'||c.id OR e.operation_id='generation-manual:'||c.id)))`,
		`UPDATE dxtv_team_point_events AS e SET member_id=m.id FROM dxtv_team_members AS m
		WHERE e.team_id=m.team_id AND e.kind='limit' AND substr(e.note,1,length(m.id)+4)='成员 '||m.id||' '`,
		`CREATE INDEX IF NOT EXISTS idx_team_ledger_time ON dxtv_team_point_events(team_id,created_at,id)`,
		`CREATE INDEX IF NOT EXISTS idx_team_ledger_member ON dxtv_team_point_events(team_id,member_id,created_at,id)`,
		`CREATE INDEX IF NOT EXISTS idx_team_ledger_source ON dxtv_team_point_events(team_id,source_event_id)`,
	}
	for _, statement := range statements {
		if err := tx.Exec(statement).Error; err != nil {
			return err
		}
	}
	return nil
}
