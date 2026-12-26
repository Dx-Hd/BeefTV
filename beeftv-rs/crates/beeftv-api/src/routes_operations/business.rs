//! 工具发现和实际请求用同一套策略。仅匹配 axum 登记的模板，避免动态 id 盖过固定路径。
use super::*;
use crate::{
    access::Account,
    api_routes::{Catalog, openapi},
    routes_features::{self, Site},
};
use axum::{Extension, http::HeaderMap};
use std::sync::Arc;

pub(super) fn available_op(actor: &Actor, id: &str) -> bool {
    !id.starts_with("conversation.")
        && !id.starts_with("skill.publish.")
        && id != "skill.script.run"
        && (id != "media.review" || !actor.read_only && actor.approval != "ask")
}

struct Effect {
    read_only: bool,
    generation: bool,
}
fn policy(method: &str, path: &str) -> Option<Effect> {
    let get = method == "GET";
    if path.contains("{*") || !matches!(method, "GET" | "PUT" | "POST" | "PATCH" | "DELETE") {
        return None;
    }
    let allowed = match path.split('/').nth(1)? {
        "skills" => {
            get && matches!(
                path,
                "/skills"
                    | "/skills/added"
                    | "/skills/{id}"
                    | "/skills/{id}/file"
                    | "/skills/{id}/files"
                    | "/skills/{id}/search"
                    | "/skills/market/search"
                    | "/skills/market/public"
                    | "/skills/market/catalog"
                    | "/skills/market/releases/{id}/{release}"
                    | "/skills/market/versions/{id}"
            )
        }
        "resources" => match path {
            "/resources/storage-usage" => get,
            "/resources"
            | "/resources/{id}"
            | "/resources/{id}/file"
            | "/resources/{id}/content"
            | "/resources/uploads"
            | "/resources/uploads/{id}/chunks/{index}"
            | "/resources/uploads/{id}/complete" => true,
            _ => false,
        },
        "creation-runs" | "creation-conversations" => get,
        "canvas-projects" => !path.ends_with("/events"),
        "assets" | "asset-folders" | "canvas-folders" | "projects" | "project-folders"
        | "voice-profiles" | "style-profiles" | "style-presets" => true,
        "tasks" => {
            (get && !path.ends_with("/text-events"))
                || matches!(path, "/tasks" | "/tasks/{id}/cancel" | "/tasks/{id}/retry")
        }
        "timeline" => path == "/timeline/render-plan" || path == "/timeline/renders",
        "settings" => {
            path == "/settings/prompt-templates" || path.starts_with("/settings/prompt-templates/")
        }
        _ => false,
    };
    allowed.then_some(Effect {
        read_only: get || path == "/timeline/render-plan",
        generation: method == "POST" && matches!(path, "/tasks" | "/tasks/{id}/retry"),
    })
}

impl Effect {
    fn check(&self, a: &Actor) -> Result<()> {
        if a.read_only && !self.read_only {
            return Err(issue(403, "read_only_client", "客户端仅有读取权限"));
        }
        if self.generation && a.approval != "caller" {
            return Err(issue(
                403,
                "generation_approval_required",
                "须通过生成提议并由所有者批准",
            ));
        }
        Ok(())
    }
}

#[derive(Clone)]
pub(crate) struct BusinessWrite(pub String);

pub(super) fn authorize(
    a: &Actor,
    method: &str,
    path: &str,
    h: &HeaderMap,
) -> Result<Option<BusinessWrite>> {
    let effect = policy(method, path)
        .ok_or_else(|| issue(403, "scope_denied", "此接口未开放给外部客户端"))?;
    effect.check(a)?;
    if effect.read_only {
        return Ok(None);
    }
    let key = auth::header(h, "x-idempotency-key");
    if h.get_all("x-idempotency-key").iter().count() != 1 || key.is_empty() {
        return Err(issue(400, "missing_op_id", "外部写入需要稳定的操作标识"));
    }
    Ok(crate::routes_tasks::operation_id(Some(&json!(key)))?.map(BusinessWrite))
}

fn descriptor(method: &str, path: &str, effect: &Effect) -> Value {
    let names = openapi::parameters(path);
    let mut fields = json!({});
    for name in &names {
        fields[*name] = json!({"type":"string","minLength":1});
    }
    let mut props = json!({"query":{"type":"object","additionalProperties":{"type":"string"}}});
    let mut required = vec![];
    if !names.is_empty() {
        props["path"] = json!({"type":"object","properties":fields,"required":names,"additionalProperties":false});
        required.push("path");
    }
    if method != "GET" {
        props["body"] = openapi::body_schema(method, path);
    }
    if !effect.read_only {
        props["operationId"] = json!({"type":"string","pattern":"^[a-zA-Z0-9:_-]{8,128}$"});
        required.push("operationId");
    }
    let mut params = json!({"type":"object","properties":props,"additionalProperties":false});
    if !required.is_empty() {
        params["required"] = json!(required);
    }
    let route = path.replace('{', ":").replace('}', "");
    let suffix = route[1..].replace(['/', '-'], "_").replace(':', "");
    let id = format!("business_{}_{suffix}", method.to_ascii_lowercase());
    let mut summary = openapi::summary(method, path);
    if effect.generation {
        summary.push_str("。提交生成，按所选渠道计费，须经外部调用方确认");
    }
    json!({"id":id,"summary":summary,"path":route,"method":method,"readOnly":effect.read_only,
        "submitsGeneration":effect.generation,"cost":if effect.generation{"selected-channel"}else{""},"params":params})
}

pub(super) async fn discover(
    State(s): State<AppState>,
    a: Actor,
    Extension(routes): Extension<Arc<Catalog>>,
    Extension(site): Extension<Site>,
    account: Option<Extension<Account>>,
) -> ApiResult<Value> {
    if !a.owner() && a.kind != "external" {
        return Err(issue(
            403,
            "owner_required",
            "需要已登记的客户端或本机所有者凭据",
        ));
    }
    let flags = routes_features::availability(&s, Some(&site), account.as_ref().map(|x| &x.0))
        .await?
        .features;
    let mut tools = vec![];
    for (path, methods) in &routes.paths {
        if flags["shortDramaEnabled"] == false
            && matches!(
                path.split('/').nth(1),
                Some("projects" | "project-folders" | "style-profiles")
            )
        {
            continue;
        }
        for method in methods {
            if let Some(effect) = policy(method, path)
                && effect.check(&a).is_ok()
            {
                tools.push(descriptor(method, path, &effect));
            }
        }
    }
    Ok(ok(
        json!({"tools":tools,"readOnly":a.read_only,"authentication":"registered-client","approval":a.approval}),
    ))
}
