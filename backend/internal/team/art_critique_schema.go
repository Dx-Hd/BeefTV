package team

import (
	"reflect"

	"gorm.io/gorm"
)

func checkArtCritiqueSchema(tx *gorm.DB) error {
	if tx.Dialector.Name() != "sqlite" {
		return ErrGenerationMode
	}
	for _, table := range []struct {
		name    string
		indexes map[string][]string
	}{
		{"dxtv_team_art_critique_runs", map[string][]string{"idx_art_run_identity": {"team_id", "client_run_id"}}},
		{"dxtv_team_art_critique_stages", map[string][]string{"idx_art_stage_operation": {"team_id", "operation_id"}, "idx_art_run_stage": {"run_id", "name"}, "idx_art_stage_charge": {"charge_id"}, "idx_art_stage_task": {"task_id"}}},
	} {
		var columns []struct {
			Name string
			Pk   int
		}
		if err := tx.Raw("SELECT name, pk FROM pragma_table_info(?)", table.name).Scan(&columns).Error; err != nil {
			return ErrGenerationMode
		}
		primary := false
		for _, column := range columns {
			if column.Name == "id" && column.Pk == 1 {
				primary = true
			}
		}
		if !primary {
			return ErrGenerationMode
		}
		var indexes []struct {
			Name    string
			Unique  int
			Partial int
		}
		if err := tx.Raw("SELECT name, \"unique\", partial FROM pragma_index_list(?)", table.name).Scan(&indexes).Error; err != nil {
			return ErrGenerationMode
		}
		for name, expected := range table.indexes {
			found := false
			for _, index := range indexes {
				if index.Name != name || index.Unique != 1 || index.Partial != 0 {
					continue
				}
				var actual []string
				if err := tx.Raw("SELECT name FROM pragma_index_info(?) ORDER BY seqno", name).Scan(&actual).Error; err != nil {
					return ErrGenerationMode
				}
				found = reflect.DeepEqual(actual, expected)
			}
			if !found {
				return ErrGenerationMode
			}
		}
	}
	return nil
}
