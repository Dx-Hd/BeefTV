package repository

import "infinite-canvas/backend/internal/model"

// TaskCreateReceipts returns owner-matched create POST records, including
// legacy logs that did not distinguish create from other request kinds.
func (r *Repository) TaskCreateReceipts(taskIDs []string) (map[string]bool, error) {
	result := make(map[string]bool, len(taskIDs))
	if len(taskIDs) == 0 {
		return result, nil
	}
	var rows []struct{ TaskID string }
	err := r.db.Model(&model.ApiCallLog{}).Select("api_call_logs.task_id").
		Joins("JOIN tasks ON tasks.id = api_call_logs.task_id AND tasks.user_id = api_call_logs.user_id").
		Where("tasks.id IN ? AND UPPER(api_call_logs.method) = ? AND COALESCE(api_call_logs.request_kind, '') IN ?", taskIDs, "POST", []string{"", "create"}).
		Group("api_call_logs.task_id").Scan(&rows).Error
	if err != nil {
		return nil, err
	}
	for _, row := range rows {
		result[row.TaskID] = true
	}
	return result, nil
}
