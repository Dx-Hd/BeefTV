use serde_json::{Value, json};

pub(super) fn query(method: &str, path: &str) -> Vec<Value> {
    let keys: &[&str] = match (method, path) {
        ("GET", "/canvas-projects") => &[
            "page",
            "pageSize",
            "projectId",
            "q",
            "sort",
            "workspaceProjectId",
            "groupBy",
            "folderId",
        ],
        ("DELETE", "/canvas-projects/{id}" | "/canvas/projects/{id}") => &["expectedRevision"],
        ("GET", "/projects") => &["page", "pageSize", "q", "sort", "status"],
        ("POST", "/tasks/{id}/retry") => &["expectedUpdatedAt"],
        _ => &[],
    };
    keys.iter()
        .map(|key| {
            let ty = if matches!(*key, "page" | "pageSize" | "expectedRevision") {
                "integer"
            } else {
                "string"
            };
            json!({"in":"query","name":key,"schema":{"type":ty}})
        })
        .collect()
}

pub(super) fn body(method: &str, path: &str) -> Option<Value> {
    let string = json!({"type":"string"});
    let integer = json!({"type":"integer"});
    let object = json!({"type":"object"});
    let watch = json!({"type":"integer","minimum":0,"maximum":15000});
    let stamps = json!({"type":"object","additionalProperties":string});
    let (required, properties) = match (method, path) {
        ("PATCH", "/canvas-projects/{id}" | "/team/canvases/{id}") => {
            let items = json!({"type":"object","properties":{
                "upsert":{"type":"array","items":object},
                "remove":{"type":"array","items":string},
                "order":{"type":"array","items":string}
            }});
            (
                vec!["opId", "expectedRevision", "delta"],
                json!({
                    "opId":string,"expectedRevision":{"type":"integer","minimum":1},
                    "delta":{"type":"object","properties":{"nodes":items,"connections":items,
                       "set":object,"unset":{"type":"array","items":string}}}
                }),
            )
        }
        ("POST", "/team/generation/batch/status") => (
            vec!["canvasId", "taskIds"],
            json!({
                "canvasId":string,"taskIds":{"type":"array","minItems":1,
                "maxItems":beeftv_db::repo_team_ledger::jobs::status::MAX_TASKS,"items":string}
            }),
        ),
        ("POST", "/task-batches/{id}") => (
            vec!["projectId", "sourceNodeId", "concurrency", "items"],
            json!({
                "projectId":string,"sourceNodeId":string,"concurrency":{"type":"integer","minimum":1,"maximum":10},
                "items":{"type":"array","minItems":1,"maxItems":256,"items":{"type":"object",
                    "required":["itemId","nodeId","task"],"properties":{"itemId":string,"nodeId":string,
                        "task":super::body_schema("POST","/tasks")}}}
            }),
        ),
        ("POST", "/task-batches/{id}/changes") => (
            vec!["projectId"],
            json!({
                "projectId":string,"revision":integer,"known":stamps,"cursor":string,"waitMs":watch
            }),
        ),
        ("POST", "/task-batches/{id}/control") => (
            vec!["projectId", "revision", "action"],
            json!({
                "projectId":string,"revision":integer,"action":{"type":"string","enum":["pause","resume","stop","retry"]},"failed":stamps
            }),
        ),
        ("POST", "/canvas-workflows/{id}/runs") => (
            vec!["clientOperationId"],
            json!({
                "clientOperationId":{"type":"string","minLength":1,"maxLength":128},"templateRevision":integer,"inputs":object
            }),
        ),
        ("POST", "/canvas-workflow-runs/changes") => (
            vec!["items"],
            json!({
                "waitMs":watch,"items":{"type":"array","minItems":1,"maxItems":100,"items":{"type":"object",
                      "required":["id"],"properties":{"id":string,"version":integer}}}
            }),
        ),
        ("POST", "/canvas-workflow-runs/{id}/retry") => {
            (vec!["expectedVersion"], json!({"expectedVersion":integer}))
        }
        _ => return None,
    };
    Some(json!({"type":"object","properties":properties,"required":required}))
}
