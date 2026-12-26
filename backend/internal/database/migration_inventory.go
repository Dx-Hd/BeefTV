package database

import (
	"crypto/sha256"
	"database/sql"
	"errors"
	"fmt"
	"slices"
	"sort"
	"strings"

	"gorm.io/gorm"
)

// These checks run offline only. Never return row contents, SQL values, paths or credentials.
type MigrationInventory struct {
	Kind     string                    `json:"kind"`
	Current  int64                     `json:"current"`
	Expected int64                     `json:"expected"`
	Ready    bool                      `json:"ready"`
	Tables   map[string]MigrationTable `json:"tables"`
	ledger   []localSchemaMigration
}
type MigrationTable struct {
	Rows     int64  `json:"rows"`
	Digest   string `json:"sha256"`
	fields   []string
	order    []string
	additive bool
	original map[string]int
}

func named(field string) string {
	return "\"" + strings.ReplaceAll(field, "\"", "\"\"") + "\""
}

func stableColumn(version int64, table, name string) bool {
	switch table {
	case "creation_submissions":
		if version < 2 {
			switch name {
			case "quote_json", "price_signature", "expires_at", "config_signature", "execution_json":
				return false
			}
		}
	case "project_units":
		if version == 0 && (name == "word_count" || name == "updated_at") {
			return false
		}
	case "dxtv_team_point_events":
		if version < 59 && (name == "member_id" || name == "charge_id") {
			return false
		}
	case "dxtv_team_generation_charges":
		if version < 38 && (name == "image_reference_key" || name == "updated_at") {
			return false
		}
	case "image_submissions":
		if version < 43 && strings.HasPrefix(name, "team_send_") {
			return false
		}
	}
	return true
}

func layout(conn *sql.DB, version int64, table string) (MigrationTable, error) {
	var t MigrationTable
	t.additive = (table == "workspaces" && version == 0) ||
		(table == "user_upload_reservations" && version < 13) ||
		(table == "canvas_workflow_revisions" && version < 24) ||
		(table == "channel_model_variants" && version < 2)
	rows, err := conn.Query("SELECT name,pk FROM pragma_table_info(?) ORDER BY pk,name", table)
	if err != nil {
		return t, err
	}
	defer rows.Close()
	for rows.Next() {
		var name string
		var primary int
		if err = rows.Scan(&name, &primary); err != nil {
			return t, err
		}
		if primary > 0 {
			t.order = append(t.order, named(name))
		}
		if stableColumn(version, table, name) {
			column := named(name)
			// Use the stored bytes rather than conversion by the Go DATETIME decoder.
			t.fields = append(t.fields, "typeof("+column+")||':'||hex("+column+")")
		}
	}
	if len(t.fields) == 0 {
		return t, errors.New("missing business table fields")
	}
	if len(t.order) == 0 {
		t.order = []string{"rowid"}
	}
	return t, rows.Err()
}

func scanMigrationTable(conn *sql.DB, table string, t MigrationTable) (MigrationTable, error) {
	query := "SELECT " + strings.Join(t.fields, ",") + " FROM " + named(table) + " ORDER BY " + strings.Join(t.order, ",")
	rows, err := conn.Query(query)
	if err != nil {
		return t, err
	}
	defer rows.Close()
	refs := make([]any, len(t.fields))
	row := make([][]byte, len(t.fields))
	for i := range refs {
		refs[i] = &row[i]
	}
	h := sha256.New()
	if t.additive {
		t.original = make(map[string]int)
	}
	t.Rows = 0
	for rows.Next() {
		if err = rows.Scan(refs...); err != nil {
			return t, err
		}
		rowHash := sha256.New()
		for _, field := range row {
			rowHash.Write(field)
			rowHash.Write([]byte{0})
		}
		key := rowHash.Sum(nil)
		h.Write(key)
		if t.additive {
			t.original[string(key)]++
		}
		t.Rows++
	}
	t.Digest = fmt.Sprintf("%x", h.Sum(nil))
	return t, rows.Err()
}

func inspectKind(db *gorm.DB, tables map[string]bool, version int64) string {
	if version > CurrentSchemaVersion {
		return "future"
	}
	if len(tables) == 0 {
		return "empty"
	}
	if tables["rs_schema_migrations"] {
		var revision, source int64
		var name string
		if err := db.Raw("SELECT version,source_version,name FROM rs_schema_migrations ORDER BY version DESC LIMIT 1").Row().Scan(&revision, &source, &name); err != nil {
			return "incomplete"
		}
		if revision > 1 {
			return "future"
		}
		if source != version {
			return "ambiguous"
		}
		if revision != 1 || name != "classify-source-and-isolate-legacy-jobs" || !tables["rs_legacy_holds"] {
			return "incomplete"
		}
	} else if tables["rs_legacy_holds"] {
		return "incomplete"
	}
	rust := tables["rs_schema_migrations"] || (tables["task_bindings"] && tables["agent_sessions"])
	goCore := tables["projects"] && tables["canvas_projects"] && tables["resources"] && tables["tasks"]
	if version == CurrentSchemaVersion {
		if !goCore || RequireLocalSchema(db) != nil {
			return "incomplete"
		}
		return "go_current"
	}
	if rust {
		if version != 0 || tables["image_submissions"] || tables["assistant_turns"] {
			return "ambiguous"
		}
		if goCore && tables["workspaces"] {
			return "rust"
		}
		return "incomplete"
	}
	if version > 0 && goCore && tables["workspaces"] {
		return "go_legacy"
	}
	if version == 0 && goCore && (tables["users"] || tables["channel_model_price_tiers"] || tables["image_submissions"]) {
		return "go_legacy"
	}
	if version != 0 || tables["local_schema_migrations"] {
		return "incomplete"
	}
	return "ambiguous"
}

// InspectMigration requires a cold source or the isolated destination, never a live workspace.
func InspectMigration(db *gorm.DB) (*MigrationInventory, error) {
	conn, err := db.DB()
	if err != nil {
		return nil, errors.New("SQLite connection unavailable")
	}
	var ok string
	if err = conn.QueryRow("PRAGMA quick_check").Scan(&ok); err != nil || ok != "ok" {
		return nil, errors.New("SQLite integrity check failed")
	}
	var violations int
	if err = conn.QueryRow("SELECT count(*) FROM pragma_foreign_key_check").Scan(&violations); err != nil || violations != 0 {
		return nil, errors.New("SQLite foreign key check failed")
	}
	names, err := conn.Query("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'")
	if err != nil {
		return nil, errors.New("cannot read schema")
	}
	tables := map[string]bool{}
	for names.Next() {
		var name string
		if err = names.Scan(&name); err != nil {
			names.Close()
			return nil, errors.New("cannot read schema")
		}
		tables[name] = true
	}
	if names.Close() != nil || names.Err() != nil {
		return nil, errors.New("cannot read schema")
	}
	inv := &MigrationInventory{Expected: CurrentSchemaVersion, Tables: map[string]MigrationTable{}}
	if tables["local_schema_migrations"] {
		inv.ledger, err = listSchemaMigrations(db)
		if err != nil {
			return nil, errors.New("cannot read migration ledger")
		}
		for _, entry := range inv.ledger {
			if entry.Version < 1 || strings.TrimSpace(entry.Name) == "" {
				return nil, errors.New("invalid migration ledger")
			}
			if entry.Version > inv.Current {
				inv.Current = entry.Version
			}
		}
	}
	inv.Kind = inspectKind(db, tables, inv.Current)
	inv.Ready = inv.Kind == "go_current"
	if !inv.Ready && inv.Kind != "go_legacy" {
		return inv, nil
	}
	for name := range tables {
		t, err := layout(conn, inv.Current, name)
		if err != nil {
			return nil, errors.New("cannot inspect existing business table")
		}
		inv.Tables[name], err = scanMigrationTable(conn, name, t)
		if err != nil {
			return nil, errors.New("cannot read existing business records")
		}
	}
	return inv, nil
}

// VerifyMigration checks all preexisting business rows using their original named fields.
// Explicit versioned rewrites and retired hosted tables are the only exceptions.
func VerifyMigration(db *gorm.DB, before *MigrationInventory) error {
	if err := assertLedgerImmutable(db, before.ledger); err != nil {
		return errors.New("historical migration identity changed")
	}
	conn, err := db.DB()
	if err != nil {
		return err
	}
	retired := hostedTables()
	sort.Strings(retired)
	for table, old := range before.Tables {
		if table == "local_schema_migrations" {
			continue
		}
		if i := sort.SearchStrings(retired, table); before.Current < 2 && i < len(retired) && retired[i] == table {
			continue
		}
		current, err := layout(conn, before.Current, table)
		if err != nil || !slices.Equal(old.order, current.order) {
			return errors.New("migration changed a protected table identity")
		}
		for _, field := range old.fields {
			if !slices.Contains(current.fields, field) {
				return errors.New("migration removed a protected historical column")
			}
		}
		now, err := scanMigrationTable(conn, table, old)
		if err != nil {
			return errors.New("migration removed an existing business table or column")
		}
		if old.Digest == now.Digest && old.Rows == now.Rows {
			continue
		}
		if old.additive && now.Rows >= old.Rows {
			for key, n := range old.original {
				if now.original[key] < n {
					return errors.New("migration removed a protected historical record")
				}
			}
			continue
		}
		return errors.New("migration changed protected business records")
	}
	return nil
}
