package database

import (
	"fmt"

	"infinite-canvas/backend/internal/artcritique"
	"infinite-canvas/backend/internal/model"

	"gorm.io/gorm"
)

func requireTeamSchema(db *gorm.DB, version int64) error {
	models := []any{&model.Team{}, &model.TeamMember{}, &model.TeamInvitation{}, &model.TeamSession{}, &model.TeamGroup{}, &model.TeamGroupMember{}, &model.TeamPointAccount{}, &model.TeamPointEvent{}, &model.TeamGenerationCharge{}, &model.TeamGenerationBatch{}, &model.TeamMemberPointLimit{}}
	if version >= 44 {
		models = append(models, &model.TeamUser{}, &model.TeamUserSession{})
	}
	if version >= 45 {
		models = append(models, &model.TeamCanvasWorkflow{}, &model.TeamCanvasWorkflowRevision{})
	}
	if version >= 46 {
		models = append(models, &model.TeamTextSubmission{})
	}
	if version >= 47 {
		models = append(models, &model.TeamCanvasWorkflowRun{})
	}
	if version >= 48 {
		models = append(models, &model.TeamCanvasWorkflowRunStep{})
	}
	if version >= 49 {
		models = append(models, &model.TeamAssistantTurn{}, &model.TeamAssistantOperation{}, &model.TeamAssistantReceipt{}, &model.TeamAssistantModelProposal{}, &model.TeamAssistantModelCall{})
	}
	if version >= 50 {
		models = append(models, &model.TeamCanvasImport{})
	}
	if version >= 51 {
		models = append(models, &model.TeamCanvasCopyReceipt{})
	}
	if version >= 52 {
		models = append(models, &model.TeamCanvasStoryboardRun{})
	}
	if version >= 53 {
		models = append(models, &model.TeamUpscaleSubmission{})
	}
	if version >= 54 {
		models = append(models, &model.TeamTranscriptionQuote{}, &model.TeamTranscriptionSubmission{})
	}
	if version >= 55 {
		models = append(models, &artcritique.Run{}, &artcritique.Stage{})
	}
	if version >= 56 {
		models = append(models, &model.TeamSkillGrant{})
	}
	for _, value := range models {
		stmt := &gorm.Statement{DB: db}
		if err := stmt.Parse(value); err != nil {
			return err
		}
		if !db.Migrator().HasTable(value) {
			return fmt.Errorf("团队表 %s 缺失", stmt.Schema.Table)
		}
		for _, column := range stmt.Schema.DBNames {
			if version < 44 && stmt.Schema.Table == "dxtv_team_members" && column == "user_id" {
				continue
			}
			has, err := sqliteHasColumn(db, stmt.Schema.Table, column)
			if err != nil {
				return err
			}
			if !has {
				return fmt.Errorf("团队表 %s 缺失列 %s", stmt.Schema.Table, column)
			}
		}
		if err := requireSQLitePrimaryKey(db, stmt.Schema.Table, stmt.Schema.PrimaryFieldDBNames); err != nil {
			return err
		}
	}
	indexes := []sqliteIndexContract{
		{table: "dxtv_team_members", name: "idx_dxtv_team_member_login", columns: []string{"team_id", "login"}, unique: true},
		{table: "dxtv_team_invitations", name: "idx_dxtv_team_invitations_secret_hash", columns: []string{"secret_hash"}, unique: true},
		{table: "dxtv_team_point_events", name: "idx_dxtv_team_point_operation", columns: []string{"team_id", "operation_id"}, unique: true},
		{table: "dxtv_team_generation_charges", name: "idx_dxtv_team_generation_op", columns: []string{"team_id", "operation_id"}, unique: true},
		{table: "dxtv_team_generation_charges", name: "idx_dxtv_team_generation_charges_task_id", columns: []string{"task_id"}, unique: true},
		{table: "dxtv_team_generation_batches", name: "idx_dxtv_team_batch_op", columns: []string{"team_id", "operation_id"}, unique: true},
	}
	if version >= 44 {
		indexes = append(indexes, sqliteIndexContract{table: "dxtv_team_users", name: "idx_dxtv_team_users_login", columns: []string{"login"}, unique: true})
	}
	if version >= 46 {
		indexes = append(indexes, sqliteIndexContract{table: "dxtv_team_text_submissions", name: "idx_dxtv_team_text_submissions_charge_id", columns: []string{"charge_id"}, unique: true})
	}
	if version >= 47 {
		indexes = append(indexes,
			sqliteIndexContract{table: "dxtv_team_canvas_workflow_runs", name: "idx_dxtv_team_workflow_run_intent", columns: []string{"team_id", "member_id", "client_operation_id"}, unique: true},
			sqliteIndexContract{table: "dxtv_team_canvas_workflow_runs", name: "idx_dxtv_team_workflow_run_step", columns: []string{"team_id", "step_operation_id"}, unique: true},
		)
	}
	if version >= 48 {
		indexes = append(indexes,
			sqliteIndexContract{table: "dxtv_team_canvas_workflow_run_steps", name: "idx_dxtv_team_wf_step_sequence", columns: []string{"team_id", "run_id", "sequence"}, unique: true},
			sqliteIndexContract{table: "dxtv_team_canvas_workflow_run_steps", name: "idx_dxtv_team_wf_step_node", columns: []string{"team_id", "run_id", "node_id"}, unique: true},
			sqliteIndexContract{table: "dxtv_team_canvas_workflow_run_steps", name: "idx_dxtv_team_wf_step_operation", columns: []string{"team_id", "step_operation_id"}, unique: true},
		)
	}
	if version >= 49 {
		indexes = append(indexes,
			sqliteIndexContract{table: "dxtv_team_assistant_model_calls", name: "idx_dxtv_team_assistant_model_calls_task_id", columns: []string{"task_id"}, unique: true},
			sqliteIndexContract{table: "dxtv_team_assistant_model_calls", name: "idx_dxtv_team_assistant_model_calls_charge_id", columns: []string{"charge_id"}, unique: true},
		)
	}
	if version >= 50 {
		indexes = append(indexes, sqliteIndexContract{table: "team_canvas_imports", name: "idx_team_canvas_import_operation", columns: []string{"team_id", "member_id", "operation_id"}, unique: true})
	}
	if version >= 51 {
		indexes = append(indexes,
			sqliteIndexContract{table: "team_canvas_copy_receipts", name: "idx_team_canvas_copy_operation", columns: []string{"team_id", "member_id", "operation_id"}, unique: true},
			sqliteIndexContract{table: "team_canvas_copy_receipts", name: "idx_team_canvas_copy_target", columns: []string{"target_canvas_id"}, unique: true},
		)
	}
	if version >= 52 {
		indexes = append(indexes,
			sqliteIndexContract{table: "team_canvas_storyboard_runs", name: "idx_team_canvas_storyboard_operation", columns: []string{"team_id", "operation_id"}, unique: true},
			sqliteIndexContract{table: "team_canvas_storyboard_runs", name: "idx_team_canvas_storyboard_charge", columns: []string{"charge_id"}, unique: true},
			sqliteIndexContract{table: "team_canvas_storyboard_runs", name: "idx_team_canvas_storyboard_task", columns: []string{"task_id"}, unique: true},
		)
	}
	if version >= 53 {
		indexes = append(indexes, sqliteIndexContract{table: "dxtv_team_upscale_submissions", name: "idx_dxtv_team_upscale_submissions_charge_id", columns: []string{"charge_id"}, unique: true})
	}
	if version >= 54 {
		indexes = append(indexes,
			sqliteIndexContract{table: "team_transcription_quotes", name: "idx_team_transcription_quote_scope", columns: []string{"team_id", "member_id", "canvas_id"}},
			sqliteIndexContract{table: "team_transcription_quotes", name: "idx_team_transcription_quotes_expires_at", columns: []string{"expires_at"}},
			sqliteIndexContract{table: "team_transcription_submissions", name: "idx_team_transcription_submissions_charge_id", columns: []string{"charge_id"}, unique: true},
			sqliteIndexContract{table: "team_transcription_submissions", name: "idx_team_transcription_submissions_quote_id", columns: []string{"quote_id"}, unique: true},
			sqliteIndexContract{table: "team_transcription_submissions", name: "idx_team_transcription_operation", columns: []string{"team_id", "member_id", "operation_id"}, unique: true},
			sqliteIndexContract{table: "team_transcription_submissions", name: "idx_team_transcription_state", columns: []string{"team_id", "state"}},
		)
	}
	if version >= 55 {
		indexes = append(indexes,
			sqliteIndexContract{table: "dxtv_team_art_critique_runs", name: "idx_art_run_identity", columns: []string{"team_id", "client_run_id"}, unique: true},
			sqliteIndexContract{table: "dxtv_team_art_critique_stages", name: "idx_art_stage_operation", columns: []string{"team_id", "operation_id"}, unique: true},
			sqliteIndexContract{table: "dxtv_team_art_critique_stages", name: "idx_art_run_stage", columns: []string{"run_id", "name"}, unique: true},
			sqliteIndexContract{table: "dxtv_team_art_critique_stages", name: "idx_art_stage_charge", columns: []string{"charge_id"}, unique: true},
			sqliteIndexContract{table: "dxtv_team_art_critique_stages", name: "idx_art_stage_task", columns: []string{"task_id"}, unique: true},
		)
	}
	if version >= 56 {
		indexes = append(indexes,
			sqliteIndexContract{table: "team_skill_grants", name: "idx_team_skill_grant_scope", columns: []string{"team_id", "member_id", "skill_id"}, unique: true},
			sqliteIndexContract{table: "team_skill_grants", name: "idx_team_skill_grant_active", columns: []string{"team_id", "member_id", "active"}},
		)
	}
	for _, index := range indexes {
		valid, err := matchesSQLiteIndex(db, index)
		if err != nil {
			return err
		}
		if !valid {
			return fmt.Errorf("团队索引 %s 定义不完整", index.name)
		}
	}
	return nil
}
