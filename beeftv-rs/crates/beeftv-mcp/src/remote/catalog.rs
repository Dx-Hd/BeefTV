use super::*;
use business::Business;
use serde::Deserialize;
use std::collections::{BTreeMap, HashSet};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Operation {
    id: String,
    summary: String,
    read_only: bool,
    #[serde(default)]
    submits_generation: bool,
    params: Value,
}

pub(super) struct Catalog {
    operations: BTreeMap<String, Operation>,
    business: Vec<Business>,
    read_only: bool,
}

fn valid_name(name: &str) -> bool {
    (1..=128).contains(&name.len())
        && name != "."
        && name != ".."
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
        && !matches!(name, "business.list" | "business.call")
}

fn excluded(id: &str) -> bool {
    id.starts_with("conversation.") || id.starts_with("skill.publish.") || id == "skill.script.run"
}

fn definition(name: &str, summary: &str, mut schema: Value, read_only: bool) -> Value {
    if !read_only {
        if !schema["properties"].is_object() {
            schema["properties"] = json!({})
        }
        schema["properties"]["operationId"] =
            json!({"type":"string","description":"本次写入的稳定操作标识。重试必须复用原值。"});
        if !schema["required"].is_array() {
            schema["required"] = json!([])
        }
        let fields = schema["required"].as_array_mut().unwrap();
        if !fields.iter().any(|v| v == "operationId") {
            fields.push(json!("operationId"))
        }
    }
    json!({"name":name,"description":summary,"inputSchema":schema,"annotations":{"readOnlyHint":read_only}})
}

fn decode_rows<T: serde::de::DeserializeOwned>(v: &mut Value, key: &str) -> Result<Vec<T>> {
    let rows = v
        .get_mut(key)
        .filter(|v| v.as_array().is_some_and(|rows| rows.len() <= 2000))
        .ok_or_else(Failure::bad_catalog)?
        .take();
    serde_json::from_value(rows).map_err(|_| Failure::bad_catalog())
}

fn readonly(doc: &Value) -> Result<bool> {
    match doc.get("readOnly") {
        Some(v) => v.as_bool().ok_or_else(Failure::bad_catalog),
        None => Ok(false),
    }
}

impl Catalog {
    pub(super) async fn load(remote: &Remote) -> Result<Self> {
        let mut ops = remote.discover(&["ops"]).await?;
        let mut api = remote.discover(&["business", "tools"]).await?;
        let read_only = remote.read_only || readonly(&ops)? || readonly(&api)?;
        let mut seen = HashSet::new();
        let mut operations = BTreeMap::new();
        for op in decode_rows::<Operation>(&mut ops, "ops")? {
            if !valid_name(&op.id) || !op.params.is_object() || !seen.insert(op.id.clone()) {
                return Err(Failure::bad_catalog());
            }
            if excluded(&op.id) || read_only && (!op.read_only || op.submits_generation) {
                continue;
            }
            operations.insert(op.id.clone(), op);
        }
        let mut business = Vec::new();
        for t in decode_rows::<Business>(&mut api, "tools")? {
            if !valid_name(&t.id) || !seen.insert(t.id.clone()) || !t.valid() {
                return Err(Failure::bad_catalog());
            }
            if !read_only || (t.read_only && !t.submits_generation) {
                business.push(t)
            }
        }
        Ok(Self {
            operations,
            business,
            read_only,
        })
    }

    pub(super) fn list(&self, all_business: bool) -> Value {
        let mut tools: Vec<_> = self
            .operations
            .values()
            .map(|op| definition(&op.id, &op.summary, op.params.clone(), op.read_only))
            .collect();
        if all_business {
            tools.extend(
                self.business
                    .iter()
                    .map(|t| definition(&t.id, &t.summary, t.schema(), t.read_only)),
            );
        } else if !self.business.is_empty() {
            let read_only = self.read_only || self.business.iter().all(|t| t.read_only);
            tools.push(definition("business.list","列出已授权接口的 ID、路径、参数、计费和权限，可按关键字或读写类型筛选。",
                json!({"type":"object","properties":{"query":{"type":"string"},"readOnly":{"type":"boolean"}},"additionalProperties":false}),true));
            tools.push(json!({"name":"business.call","description":if read_only{"按 business.list 返回的 ID 调用只读接口。"}
                else{"只调用 business.list 已列出的接口。写入需要稳定 operationId，生成前请先向用户确认计费。"},
                "inputSchema":business::schema(read_only),"annotations":{"readOnlyHint":read_only}}));
        }
        json!({"tools":tools})
    }

    pub(super) async fn dispatch(&self, remote: &Remote, name: &str, mut args: Value) -> Result<Value> {
        if let Some(op) = self.operations.get(name) {
            let fields = args.as_object_mut().ok_or_else(Failure::invalid)?;
            let operation = fields.remove("operationId");
            let id = operation_id(operation.as_ref(), op.read_only, false)?.unwrap_or_default();
            if fields.remove("opId").is_some_and(|alias| alias != id) {
                return Err(Failure::invalid());
            }
            if op.params["additionalProperties"] == false {
                beeftv_ops::catalog::validate(&op.params, &args).map_err(|_| Failure::invalid())?;
            }
            return remote.invoke(name, id, args).await;
        }
        if self.business.is_empty() {
            return Err(Failure::unavailable());
        }
        if !remote.all_business && name == "business.list" {
            return business::list(&self.business, args);
        }
        let tool = if remote.all_business {
            self.business.iter().find(|t| t.id == name)
        } else if name == "business.call" {
            let id = args
                .as_object_mut()
                .and_then(|obj| obj.remove("tool"))
                .ok_or_else(Failure::invalid)?;
            self.business.iter().find(|t| t.id == id)
        } else {
            None
        };
        let tool =
            tool.ok_or_else(|| Failure::new(404, "unknown_business_tool", "请使用已获授权的业务接口"))?;
        tool.call(remote, args, &self.business).await
    }
}
