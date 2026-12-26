use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::{Method, RequestBuilder, multipart};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use transport::{BUSINESS_LIMIT, literal};

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Business {
    pub id: String,
    pub summary: String,
    method: String,
    path: String,
    pub read_only: bool,
    #[serde(default)]
    pub submits_generation: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    cost: String,
    pub params: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Filter {
    #[serde(default)]
    query: String,
    read_only: Option<bool>,
}

pub(super) fn list(tools: &[Business], args: Value) -> Result<Value> {
    let filter: Filter = serde_json::from_value(args).map_err(|_| Failure::invalid())?;
    let needle = filter.query.trim().to_lowercase();
    let rows: Vec<_> = tools
        .iter()
        .filter(|tool| {
            filter.read_only.is_none_or(|v| v == tool.read_only)
                && (needle.is_empty()
                    || [&tool.id, &tool.path, &tool.summary]
                        .iter()
                        .any(|s| s.to_lowercase().contains(&needle)))
        })
        .collect();
    Ok(json!({"tools":rows,"count":rows.len()}))
}

fn file_schema() -> Value {
    json!({"type":"object","required":["name","data"],"additionalProperties":false,
        "properties":{"name":{"type":"string"},"mimeType":{"type":"string"},
        "data":{"type":"string","description":"文件内容的 base64 编码，单次最多 64 MiB"}}})
}

pub(super) fn schema(read_only: bool) -> Value {
    let mut schema = json!({"type":"object","additionalProperties":false,"required":["tool"],"properties":{
        "tool":{"type":"string","description":"business.list 返回的 ID"},
        "path":{"type":"object","additionalProperties":{"type":"string"}},
        "query":{"type":"object","additionalProperties":{"type":"string"}},
        "body":{"description":"接口需要的 JSON 请求体"}}});
    if !read_only {
        schema["properties"]["file"] = file_schema();
        schema["properties"]["operationId"] = json!({"type":"string","pattern":"^[a-zA-Z0-9:_-]{8,128}$",
            "description":"写请求须带稳定操作标识，再次提交同一请求应复用此值"});
    }
    schema
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Arguments {
    #[serde(default)]
    path: BTreeMap<String, String>,
    #[serde(default)]
    query: BTreeMap<String, String>,
    #[serde(default)]
    body: Value,
    file: Option<Attachment>,
    operation_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Attachment {
    name: String,
    #[serde(default)]
    mime_type: String,
    data: String,
}

fn field<'a>(body: &'a mut Value, key: &str) -> Result<&'a mut Value> {
    if body.is_null() {
        *body = json!({})
    }
    let obj = body.as_object_mut().ok_or_else(Failure::invalid)?;
    Ok(obj.entry(key).or_insert(Value::Null))
}

fn bind_task_id(body: &mut Value, id: &str) -> Result<()> {
    for nested in [false, true] {
        let target = if nested {
            field(field(body, "input")?, "metadata")?
        } else {
            &mut *body
        };
        let existing = field(target, "clientOperationId")?;
        if !existing.is_null() && existing != "" && existing != id {
            return Err(Failure::new(
                400,
                "operation_id_conflict",
                "任务操作标识与本次 operationId 不一致",
            ));
        }
        *existing = json!(id);
    }
    Ok(())
}

fn multipart(
    request: RequestBuilder,
    upload: Attachment,
    content: Vec<u8>,
    body: Value,
) -> Result<RequestBuilder> {
    let mut part = multipart::Part::bytes(content).file_name(upload.name);
    if !upload.mime_type.is_empty() {
        if upload.mime_type.chars().any(char::is_control) {
            return Err(Failure::invalid());
        }
        part = part.mime_str(&upload.mime_type).map_err(|_| Failure::invalid())?;
    }
    let mut form = multipart::Form::new().part("file", part);
    if !body.is_null() {
        for (key, v) in body.as_object().ok_or_else(Failure::invalid)? {
            if key == "file" || !literal(key) || key.len() > 128 {
                return Err(Failure::invalid());
            }
            let value = match v {
                Value::String(s) => s.to_owned(),
                Value::Bool(_) | Value::Number(_) => v.to_string(),
                _ => return Err(Failure::invalid()),
            };
            form = form.text(key.clone(), value);
        }
    }
    Ok(request.multipart(form))
}

impl Business {
    fn chunk(&self) -> bool {
        self.method == "PUT"
            && self.path.starts_with("/resources/uploads/")
            && self.path.contains("/chunks/")
    }
    fn upload(&self) -> bool {
        self.method == "POST"
            && matches!(self.path.as_str(), "/resources" | "/plugins" | "/skills/install")
    }

    pub(super) fn valid(&self) -> bool {
        if !matches!(self.method.as_str(), "GET" | "POST" | "PATCH" | "PUT" | "DELETE")
            || !self.params.is_object()
            || !self.path.starts_with('/')
            || self.path.len() > 1024
        {
            return false;
        }
        let mut pieces = self.path[1..].split('/');
        let Some(root) = pieces.next() else { return false };
        if !literal(root)
            || matches!(
                root,
                "ops" | "assistant" | "agent" | "team" | "teams" | "business" | "system-config" | "api"
            )
        {
            return false;
        }
        let mut names = HashSet::new();
        pieces.all(|p| match p.strip_prefix(':') {
            Some(name) => literal(name) && names.insert(name),
            None => literal(p),
        })
    }

    pub(super) fn schema(&self) -> Value {
        let mut schema = self.params.clone();
        if self.chunk() || self.upload() {
            if !schema["properties"].is_object() {
                schema["properties"] = json!({});
            }
            schema["properties"]["file"] = file_schema()
        }
        schema
    }

    // Assemble segments relative to the fixed API base. User strings are never
    // interpreted as a URL, route template, query string, or filesystem path.
    fn endpoint(
        &self,
        remote: &Remote,
        params: &BTreeMap<String, String>,
        catalog: &[Business],
    ) -> Result<Url> {
        let mut used = 0;
        let mut segments = Vec::new();
        for part in self.path[1..].split('/') {
            if let Some(name) = part.strip_prefix(':') {
                used += 1;
                segments.push(params.get(name).ok_or_else(Failure::invalid)?.as_str());
            } else {
                segments.push(part);
            }
        }
        if used != params.len() {
            return Err(Failure::invalid());
        }
        // A literal sibling (e.g. /projects/export) wins over /projects/:id
        // in the server router. Reject a substitution which changes handlers.
        if used > 0
            && catalog.iter().any(|t| {
                if t.id == self.id || t.method != self.method {
                    return false;
                }
                let parts: Vec<_> = t.path[1..].split('/').collect();
                parts.len() == segments.len()
                    && parts.iter().filter(|p| p.starts_with(':')).count() <= used
                    && parts
                        .iter()
                        .zip(&segments)
                        .all(|(part, seg)| part.starts_with(':') || part == seg)
            })
        {
            return Err(Failure::new(400, "ambiguous_path", "路径参数与其他业务接口冲突"));
        }
        remote.path(&segments)
    }

    pub(super) async fn call(
        &self,
        remote: &Remote,
        args: Value,
        catalog: &[Business],
    ) -> Result<Value> {
        operation_id(args.get("operationId"), self.read_only, true)?;
        let mut input: Arguments = serde_json::from_value(args).map_err(|_| Failure::invalid())?;
        let url = self.endpoint(remote, &input.path, catalog)?;
        let method = Method::from_bytes(self.method.as_bytes()).map_err(|_| Failure::bad_catalog())?;
        let mut request = remote.http.request(method, url).query(&input.query);
        if let Some(id) = &input.operation_id {
            request = request.header("x-idempotency-key", id);
            if self.path == "/tasks" && self.method == "POST" {
                bind_task_id(&mut input.body, id)?;
            }
        }
        if let Some(file) = input.file {
            if (!self.upload() && !self.chunk())
                || self.read_only
                || file.name.trim().is_empty()
                || file.name.len() > 255
                || matches!(file.name.as_str(), "." | "..")
                || file.name.contains(['/', '\\', '"', ':'])
                || file.name.chars().any(char::is_control)
            {
                return Err(Failure::invalid());
            }
            let content = STANDARD.decode(&file.data).map_err(|_| Failure::invalid())?;
            if content.len() > BUSINESS_LIMIT {
                return Err(Failure::new(413, "file_too_large", "请使用分片上传"));
            }
            request = if self.chunk() {
                if !input.body.is_null() {
                    return Err(Failure::invalid());
                }
                request
                    .header("content-type", "application/octet-stream")
                    .body(content)
            } else {
                multipart(request, file, content, input.body)?
            }
        } else if !input.body.is_null() {
            if self.method == "GET" {
                return Err(Failure::invalid());
            }
            request = request.json(&input.body);
        }
        remote.send(request, true).await
    }
}
