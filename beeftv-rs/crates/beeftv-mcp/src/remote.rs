//! The registered client is the only remote identity. Refresh both catalogs
//! before dispatch so revocation or a role downgrade takes effect immediately.
mod business;
mod catalog;
mod content;
mod transport;

use catalog::Catalog;
pub(crate) use content::redact;
use reqwest::Client;
use serde_json::{Value, json};
use url::Url;

pub struct Remote {
    http: Client,
    base: Url,
    secret: String,
    read_only: bool,
    all_business: bool,
}

#[derive(Debug)]
pub struct Failure {
    code: i64,
    reason: String,
    message: &'static str,
}

type Result<T> = std::result::Result<T, Failure>;

impl Failure {
    fn new(code: i64, reason: &str, message: &'static str) -> Self {
        Self {
            code,
            reason: reason.to_owned(),
            message,
        }
    }

    fn invalid() -> Self {
        Self::new(400, "invalid_params", "工具参数无效")
    }

    fn bad_catalog() -> Self {
        Self::new(502, "invalid_catalog", "服务器返回的工具目录无效")
    }

    fn transport() -> Self {
        Self::new(
            502,
            "transport_failed",
            "工作区请求未得到有效回执，请先核对原操作",
        )
    }

    fn unavailable() -> Self {
        Self::new(404, "unknown_tool", "工具未登记或已无权使用，请刷新工具目录")
    }

    pub(crate) fn json(&self) -> Value {
        json!({"code":self.code,"reason":self.reason,"message":self.message})
    }
}

impl Remote {
    pub async fn tools(&self) -> Result<Value> {
        let catalog = Catalog::load(self).await?;
        Ok(catalog.list(self.all_business))
    }

    pub async fn call(&self, name: &str, args: Value) -> Result<Value> {
        if !args.is_object() {
            return Err(Failure::invalid());
        }
        let catalog = Catalog::load(self).await?;
        let result = catalog.dispatch(self, name, args).await?;
        Ok(content::mcp(result))
    }
}

fn operation_id(value: Option<&Value>, read_only: bool, business: bool) -> Result<Option<&str>> {
    if read_only {
        return if value.is_some() {
            Err(Failure::invalid())
        } else {
            Ok(None)
        };
    }
    let id = value.and_then(Value::as_str).ok_or_else(|| {
        Failure::new(
            400,
            "missing_operation_id",
            "写操作必须提供 operationId，重试需复用原值",
        )
    })?;
    if id.is_empty()
        || id.trim() != id
        || id.len() > 512
        || id.chars().any(char::is_control)
        || (business
            && (!(8..=128).contains(&id.len())
                || !id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b":_-".contains(&c))))
    {
        return Err(Failure::new(400, "invalid_operation_id", "操作标识格式无效"));
    }
    Ok(Some(id))
}
