package database

import (
	"errors"
	"os"
	"path/filepath"
	"testing"

	"gorm.io/gorm"
)

// Build local cross-runtime samples with the actual historical migrations.
// No production database is opened, copied or included in the test suite.
func TestExportMigrationFixtures(t *testing.T) {
	root := os.Getenv("BEEFTV_SCHEMA_FIXTURE_DIR")
	if root == "" {
		t.Skip("set BEEFTV_SCHEMA_FIXTURE_DIR to an empty temporary test directory")
	}
	if !filepath.IsAbs(root) {
		t.Fatal("fixture directory must be absolute")
	}
	if err := os.MkdirAll(root, 0700); err != nil {
		t.Fatal(err)
	}
	entries, err := os.ReadDir(root)
	if err != nil || len(entries) != 0 {
		t.Fatal("fixture directory must be empty")
	}
	for _, name := range []string{"product-v1", "agent-v6", "product-v7", "preview-v9", "go-v58", "go-v59", "future", "damaged"} {
		t.Run(name, func(t *testing.T) {
			path := filepath.Join(root, name+".db")
			db, err := Open(Config{DSN: path})
			if err != nil {
				t.Fatal(err)
			}
			if err = ConfigurePool(db); err != nil {
				t.Fatal(err)
			}
			sqlDB, err := db.DB()
			if err != nil {
				t.Fatal(err)
			}
			defer sqlDB.Close()
			exec := func(q string) {
				t.Helper()
				if e := db.Exec(q).Error; e != nil {
					t.Fatal(e)
				}
			}
			if _, known := historicalLayouts()[name]; known {
				stampHistorical(t, db, name)
				exec("INSERT INTO workspaces(id,name,created_at,updated_at) VALUES('owner','原工作区',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)")
				return
			}
			beforeLedger := errors.New("stop before the v59 ledger link migration")
			err = migrateLocalSchema(db, func(version int64) error {
				if version == 59 {
					return beforeLedger
				}
				return nil
			})
			if !errors.Is(err, beforeLedger) {
				t.Fatalf("populate v58: %v", err)
			}
			seedMigrationData(t, db)
			if name == "go-v58" {
				return
			}
			if err = MigrateLocalSchema(db); err != nil {
				t.Fatal(err)
			}
			if err = RequireLocalSchema(db); err != nil {
				t.Fatal(err)
			}
			switch name {
			case "future":
				exec("INSERT INTO local_schema_migrations(version,name,applied_at) VALUES(60,'unsupported',CURRENT_TIMESTAMP)")
			case "damaged":
				exec("DROP INDEX idx_tasks_user_client_op")
				exec("CREATE INDEX idx_tasks_user_client_op ON tasks(client_operation_id,user_id)")
			}
		})
	}
}

func seedMigrationData(t *testing.T, db *gorm.DB) {
	t.Helper()
	for _, query := range []string{
		"UPDATE workspaces SET id='owner',name='历史工作区'",
		"INSERT INTO projects(id,user_id,name,type,status,revision,created_at,updated_at) VALUES('p','owner','测试剧','short_drama','active',5,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)",
		"INSERT INTO project_units(id,project_id,kind,title,source_text,word_count,status,position,created_at,updated_at) VALUES('chapter','p','episode','第一集','桥下',2,'active',1,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)",
		"INSERT INTO canvas_projects(id,user_id,project_id,title,payload_json,revision,created_at,updated_at) VALUES('canvas','owner','p','历史画布','{\"nodes\":[{\"id\":\"n\",\"type\":\"image\",\"metadata\":{\"storageKey\":\"resource:r\"}}],\"connections\":[]}',3,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)",
		"INSERT INTO canvas_unit_links(id,canvas_id,project_id,unit_id,role,created_at) VALUES('link','canvas','p','chapter','primary',CURRENT_TIMESTAMP)",
		"INSERT INTO resources(id,user_id,kind,status,provider,object_key,mime_type,size,e_tag,created_at,updated_at) VALUES('r','owner','image','ready','local','owner/r.png','image/png',12,'fixture-tag',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)",
		"INSERT INTO assets(id,user_id,kind,status,title,payload_json,created_at,updated_at) VALUES('a','owner','image','active','物件','{\"data\":{\"storageKey\":\"resource:r\"}}',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)",
		"INSERT INTO canvas_snapshots(id,canvas_id,user_id,title,revision,payload_json,reason,created_at) SELECT 'snap',id,user_id,title,2,payload_json,'manual',CURRENT_TIMESTAMP FROM canvas_projects",
		"INSERT INTO canvas_snapshot_resources(snapshot_id,resource_id) VALUES('snap','r')",
		"INSERT INTO agent_op_records(user_id,op_id,op,payload_hash,status,result_json,created_at,updated_at) VALUES('owner','op','canvas.node.update','history','succeeded','{\"nodeId\":\"n\"}',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)",
		"INSERT INTO assistant_turns(user_id,canvas_id,turn_id,state,permission_mode,created_at,updated_at) VALUES('owner','canvas','turn','completed','read-only',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)",
		"ALTER TABLE tasks ADD COLUMN preview_marker TEXT",
		"INSERT INTO tasks(id,user_id,project_id,type,status,client_operation_id,client_operation_hash,input_json,result_json,created_at,updated_at,preview_marker) VALUES('done','owner','canvas','canvas_image','succeeded','op-done','hash','{}','{\"outputs\":[{\"resourceId\":\"r\"}]}',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP,'keep')",
		"INSERT INTO tasks(id,user_id,project_id,type,status,client_operation_id,input_json,created_at,updated_at) VALUES('pending','owner','canvas','canvas_image','queued','op-pending','{}',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)",
		"INSERT INTO tasks(id,user_id,project_id,type,status,client_operation_id,route_run,provider_request_id,input_json,created_at,updated_at) VALUES('running','team','canvas','canvas_image','running','op-running',1,'provider-accepted','{}',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)",
		"INSERT INTO dxtv_teams(id,workspace_id,name,created_at,updated_at) VALUES('team','owner','测试团队',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)",
		"INSERT INTO dxtv_team_members(id,team_id,login,display_name,password_hash,role,active,created_at,updated_at) VALUES('member','team','test-member','test-member','disabled-fixture','member',0,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)",
		"INSERT INTO dxtv_team_point_accounts(team_id,balance,updated_at) VALUES('team',88,CURRENT_TIMESTAMP)",
		"INSERT INTO dxtv_team_generation_charges(id,team_id,member_id,operation_id,request_hash,canvas_id,node_id,task_id,route_run,status,kind,model_key,resolution,duration_ms,points,points_per_second,api_cost_micros,api_cost_micros_per_sec,rate_revision,config_revision,canvas_revision,created_at,updated_at) VALUES('charge','team','member','op-running','hash','canvas','n','running',1,'reserved','image','fixture','',0,12,0,0,0,1,1,3,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)",
		"INSERT INTO dxtv_team_point_events(id,team_id,operation_id,actor_id,kind,amount,note,created_at) VALUES('deposit','team','initial','owner','credit',100,'测试入账',CURRENT_TIMESTAMP),('event','team','generation-reserve:charge','owner','reserve',-12,'预留',CURRENT_TIMESTAMP)",
	} {
		if err := db.Exec(query).Error; err != nil {
			t.Fatal(err)
		}
	}
}
