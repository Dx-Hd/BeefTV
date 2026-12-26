//! Discovery and input checking use the same descriptors for the UI, local clients and the host.
use beeftv_core::{AppError, ErrorReason};
use serde_json::{Value, json};
use std::{
    fs::OpenOptions,
    io::{self, Write},
    path::Path,
    sync::OnceLock,
};

/// Created only during local application startup; never sent over an API.
pub fn ensure_owner_token(dir: &Path) -> io::Result<()> {
    if dir == Path::new(":memory:") {
        return Ok(());
    }
    let path = dir.join("agent_owner_token");
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    use uuid::Uuid;
    match options.open(&path) {
        Ok(mut file) => {
            write!(file, "{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())?;
            file.sync_all()
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            if !std::fs::symlink_metadata(&path)?.is_file()
                || std::fs::read_to_string(&path)?.trim().is_empty()
            {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "工作区本机凭据不可用"));
            }
            Ok(())
        }
        Err(e) => Err(e),
    }
}

pub fn descriptors() -> &'static [Value] {
    static ALL: OnceLock<Vec<Value>> = OnceLock::new();
    ALL.get_or_init(|| {
        serde_json::from_str(include_str!("catalog.json")).expect("invalid operation schema")
    })
}

pub fn descriptor(id: &str) -> Option<&'static Value> {
    descriptors().iter().find(|d| d["id"] == id)
}

pub fn catalog(readonly: bool, assistant_mode: Option<&str>) -> Vec<Value> {
    descriptors()
        .iter()
        .filter(|op| {
            (!readonly || op["readOnly"] == true)
                && assistant_mode.is_none_or(|mode| {
                    op["assistantModes"]
                        .as_array()
                        .is_some_and(|modes| modes.iter().any(|v| v == mode))
                })
        })
        .cloned()
        .map(|mut d| {
            if assistant_mode.is_some() {
                if let Some(props) = d["params"]["properties"].as_object_mut() {
                    props.remove("operationId");
                }
                if let Some(required) = d["params"]["required"].as_array_mut() {
                    required.retain(|x| x != "operationId");
                }
            }
            d
        })
        .collect()
}

pub fn guide() -> Value {
    const TEXT: &str = include_str!("agent_guide.txt");
    let fingerprint = beeftv_core::password::sha256_hex(TEXT);
    json!({"name":"beeftv-canvas","version":&fingerprint[..12],"contentHash":fingerprint,"text":TEXT})
}

fn fits(value: &Value, kind: &str) -> bool {
    match kind {
        "string" => value.is_string(),
        "integer" => value.is_i64() || value.is_u64(),
        "number" => value.is_number(),
        "object" => value.is_object(),
        "array" => value.is_array(),
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        _ => false,
    }
}

pub fn validate(schema: &Value, params: &Value) -> Result<(), AppError> {
    fn check(s: &Value, v: &Value, path: &str) -> Result<(), AppError> {
        let invalid = || {
            AppError::bad_request(format!("操作参数 {path} 无效"))
                .with_reason(ErrorReason::Custom("invalid_params".into()))
        };
        if s["type"].as_str().is_some_and(|k| !fits(v, k))
            || s["type"]
                .as_array()
                .is_some_and(|items| !items.iter().any(|t| fits(v, t.as_str().unwrap_or_default())))
            || s["enum"].as_array().is_some_and(|items| !items.contains(v))
        {
            return Err(invalid());
        }
        let within = |n: f64, min: &str, max: &str| {
            s[min].as_f64().is_none_or(|lo| n >= lo) && s[max].as_f64().is_none_or(|hi| n <= hi)
        };
        match v {
            Value::Object(fields) => {
                if !within(fields.len() as f64, "minProperties", "maxProperties") {
                    return Err(invalid());
                }
                for name in s["required"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                {
                    if name != "operationId" && !fields.contains_key(name) {
                        return Err(AppError::bad_request(format!("缺少 {path}.{name}"))
                            .with_reason(ErrorReason::Custom("invalid_params".into())));
                    }
                }
                for (name, value) in fields {
                    if let Some(sub) = s["properties"].get(name) {
                        check(sub, value, &format!("{path}.{name}"))?
                    } else if path == "params" || s["additionalProperties"] == false {
                        return Err(AppError::bad_request(format!("未知字段 {path}.{name}"))
                            .with_reason(ErrorReason::Custom("unknown_field".into())));
                    } else if s["additionalProperties"].is_object() {
                        check(&s["additionalProperties"], value, path)?
                    }
                }
            }
            Value::Array(items) => {
                if !within(items.len() as f64, "minItems", "maxItems") {
                    return Err(invalid());
                }
                if s["items"].is_object() {
                    for (i, item) in items.iter().enumerate() {
                        check(&s["items"], item, &format!("{path}[{i}]"))?
                    }
                }
            }
            Value::String(text) if !within(text.chars().count() as f64, "minLength", "maxLength") => {
                return Err(invalid());
            }
            Value::Number(n) if !within(n.as_f64().ok_or_else(invalid)?, "minimum", "maximum") => {
                return Err(invalid());
            }
            _ => {}
        }
        Ok(())
    }
    check(schema, params, "params")
}
