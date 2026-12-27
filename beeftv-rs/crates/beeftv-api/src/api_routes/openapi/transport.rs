use super::*;
use beeftv_db::repo::workflow_pages::{MAX_CURSOR, MAX_LIMIT};

fn headers() -> Value {
    json!({
        "X-Request-ID":{"$ref":"#/components/headers/RequestId"},
        "X-Canvas-Trace-ID":{"$ref":"#/components/headers/CanvasTraceId"}
    })
}

pub(super) fn parameters() -> [Value; 2] {
    [
        json!({"$ref":"#/components/parameters/CanvasTraceId"}),
        json!({"$ref":"#/components/parameters/TraceParent"}),
    ]
}

pub(super) fn response_headers(response: &mut Value) {
    if response.get("$ref").is_none() {
        response["headers"] = headers();
    }
}

pub(super) fn register(components: &mut Value) {
    let trace =
        json!({"type":"string","minLength":1,"maxLength":96,"pattern":"^[A-Za-z0-9._:-]{1,96}$"});
    components["parameters"] = json!({
        "CanvasTraceId":{"name":"X-Canvas-Trace-ID","in":"header","required":false,
            "description":"可选的追踪标识。去除首尾空白后最多 96 个 ASCII 字符。缺失、重复、格式无效或疑似凭据时由服务端生成。",
            "schema":trace},
        "TraceParent":{"name":"traceparent","in":"header","required":false,
            "description":"可选的 W3C 追踪上下文。有效时优先使用其中的 trace ID。",
            "schema":{"type":"string"}}
    });
    components["headers"] = json!({
        "RequestId":{"description":"本次 HTTP 请求的唯一标识，由服务端生成。客户端传入的同名请求头不会生效。",
            "schema":{"type":"string","pattern":"^req-[0-9a-f]{24}$"}},
        "CanvasTraceId":{"description":"本次请求采用的追踪标识，可用于关联后续处理和诊断。",
            "schema":trace}
    });
    for value in components["responses"]
        .as_object_mut()
        .unwrap()
        .values_mut()
    {
        response_headers(value);
    }
    components["schemas"]["WorkflowPage"] = json!({
        "type":"object","required":["workflows"],"properties":{
            "nextCursor":{"type":"string","minLength":1,"maxLength":MAX_CURSOR,"description":"还有下一页时返回。末页省略。"},
            "workflows":{"type":"array","maxItems":MAX_LIMIT,"items":{
                "type":"object","required":["id","name","description","revision","definition","createdAt","updatedAt"],
                "properties":{"id":{"type":"string"},"name":{"type":"string"},"description":{"type":"string"},
                    "revision":{"type":"integer","format":"int64","minimum":1},"definition":{"type":"object"},
                    "createdAt":{"type":"string"},"updatedAt":{"type":"string"}}
            }}
        }
    });
}

pub(super) fn workflows(entry: &mut Value, method: &str, team: bool) {
    entry["summary"] = json!(if team {
        "分页读取团队工作流模板"
    } else {
        "分页读取个人工作流模板"
    });
    entry["description"] = json!(
        "按最近编辑时间和模板 ID 倒序排列。后续页需沿用同一工作区的游标，目录变化后请从第一页重新读取。"
    );
    entry["parameters"].as_array_mut().unwrap().extend([
        json!({"name":"limit","in":"query","required":false,"description":"单页最多返回的模板数量。",
            "schema":{"type":"integer","minimum":1,"maximum":MAX_LIMIT,"default":MAX_LIMIT}}),
        json!({"name":"cursor","in":"query","required":false,"description":"首页省略。续页原样传入上页的 nextCursor。",
            "schema":{"type":"string","minLength":1,"maxLength":MAX_CURSOR}})
    ]);
    if method == "GET" {
        entry["responses"]["200"] = success(
            "工作流模板列表",
            json!({"$ref":"#/components/schemas/WorkflowPage"}),
        );
    }
    entry["responses"]["400"] = failure("页大小或游标无效，或游标不属于当前工作区。");
    entry["responses"]["409"] = failure("列表已变化，请省略游标重新读取。");
}

pub(super) fn cancel_upload(entry: &mut Value) {
    entry["summary"] = json!("取消未完成的分片上传");
    entry["description"] =
        json!("清理本工作区指定上传会话的临时分片并释放预留容量。已完成的资源不受影响。");
    let id = &mut entry["parameters"][0];
    id["description"] = json!("创建分片上传时返回的 uploadId。");
    id["schema"] = json!({"type":"string","format":"uuid","pattern":"^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$"});
    entry["responses"]["200"] = success(
        "上传会话已取消",
        json!({
            "type":"object","required":["cancelled"],"properties":{"cancelled":{"type":"boolean","enum":[true]}}
        }),
    );
    entry["responses"]["400"] = failure("上传会话 ID 格式无效。");
    entry["responses"]["404"] = failure("上传会话不存在、已过期或不属于当前工作区。");
    entry["responses"]["409"] = failure("上传已完成、会话状态已变化或分片目录异常，无法取消。");
}
