package mediaevidence

// CreatePathSQL excludes known reference uploads while treating ambiguous paths
// as possible media creation. The table must be named api_call_logs.
const CreatePathSQL = `(api_call_logs.path IS NULL OR
	(LOWER(api_call_logs.path) NOT LIKE '%/media/uploads' AND LOWER(api_call_logs.path) NOT LIKE '%/media/uploads/%') OR
	LOWER(api_call_logs.path) LIKE '%/images/generations' OR LOWER(api_call_logs.path) LIKE '%/images/edits' OR
	LOWER(api_call_logs.path) LIKE '%/media/tasks')`
