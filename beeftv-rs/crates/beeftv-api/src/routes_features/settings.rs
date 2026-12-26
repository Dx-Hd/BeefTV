//! 外观公共文档只投影已知字段。主题只允许预设令牌、有限数值和十六进制颜色。
use super::*;
use std::{collections::HashSet, sync::LazyLock};

pub(super) static CATALOG: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../../../../backend/internal/appearance/runtime_catalog.json"
    ))
    .expect("invalid embedded appearance contract")
});

fn invalid() -> AppError {
    AppError::bad_request("外观配置包含无效的字段、颜色或组件参数")
}

fn slug(id: &str, max: usize) -> bool {
    (1..=max).contains(&id.len())
        && !id.starts_with('-')
        && !id.ends_with('-')
        && id
            .bytes()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == b'-')
}
fn text(raw: &Value, max: usize, multiline: bool) -> Result<String, AppError> {
    let value = raw
        .as_str()
        .ok_or_else(invalid)?
        .trim()
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    if value.chars().count() > max || value.chars().any(|c| c.is_control() && c != '\n') {
        return Err(invalid());
    }
    Ok(if multiline {
        value
    } else {
        value.replace('\n', " ")
    })
}

fn component(key: &str, value: &Value) -> bool {
    let (low, high) = match key {
        "buttonRadius" | "inputRadius" | "menuRadius" => (0, 32),
        "cardRadius" | "overlayRadius" => (0, 40),
        "checkboxRadius" => (0, 12),
        "controlHeight" => (30, 48),
        "controlHeightSmall" => (24, 40),
        "controlHeightLarge" => (36, 56),
        "borderWidth" => (1, 3),
        "focusRingWidth" => (1, 4),
        "iconSize" => (12, 24),
        "buttonFontWeight" => (400, 700),
        "hoverLift" => (0, 4),
        "motionFast" => (0, 400),
        "motionNormal" => (0, 800),
        "shadowStyle" => return matches!(value.as_str(), Some("none" | "soft" | "strong")),
        _ => return false,
    };
    value.as_i64().is_some_and(|n| (low..=high).contains(&n))
}
fn theme(candidate: &Value, base: &Value) -> Result<Value, AppError> {
    let id = text(&candidate["id"], 64, false)?.to_ascii_lowercase();
    if !slug(&id, 64) {
        return Err(invalid());
    }
    let default = &base["skinThemes"];
    let mut output = default
        .as_array()
        .and_then(|rows| rows.iter().find(|item| item["id"] == id))
        .unwrap_or(&default[0])
        .clone();
    output["locked"] = json!(id == "classic");
    output["id"] = json!(id);
    for (field, limit) in [("name", 40), ("description", 100)] {
        if let Some(v) = candidate.get(field) {
            output[field] = json!(text(v, limit, false)?)
        }
    }
    let tokens = candidate["tokens"].as_object().ok_or_else(invalid)?;
    for (group, values) in tokens {
        let permitted = output["tokens"]
            .get_mut(group)
            .and_then(Value::as_object_mut)
            .ok_or_else(invalid)?;
        for (key, value) in values.as_object().ok_or_else(invalid)? {
            let dest = permitted.get_mut(key).ok_or_else(invalid)?;
            if group == "components" {
                if !component(key, value) {
                    return Err(invalid());
                }
                *dest = value.clone();
            } else {
                let color = text(value, 9, false)?.to_ascii_lowercase();
                if color.is_empty() {
                    continue;
                }
                if !matches!(color.len(), 7 | 9)
                    || !color.starts_with('#')
                    || !color[1..].bytes().all(|c| c.is_ascii_hexdigit())
                {
                    return Err(invalid());
                }
                *dest = json!(color);
            }
        }
    }
    Ok(output)
}

pub(super) fn normalize(raw: &Value, writing: bool) -> Result<Value, AppError> {
    let base = &CATALOG["settings"];
    let mut out = base.clone();
    for (field, value) in raw.as_object().ok_or_else(invalid)? {
        let key = field.as_str();
        if key == "schemaVersion" {
            continue;
        }
        if base.get(field).is_none() {
            if writing {
                return Err(invalid());
            }
            continue;
        }
        if key == "skinThemes" {
            let mut seen = HashSet::new();
            let mut result = Vec::new();
            let rows = value.as_array().ok_or_else(invalid)?;
            if rows.len() > 64 {
                return Err(invalid());
            }
            for row in rows {
                let checked = theme(row, base)?;
                if !seen.insert(checked["id"].as_str().unwrap_or_default().to_owned()) {
                    return Err(invalid());
                }
                result.push(checked);
            }
            if !result.is_empty() {
                out[field] = Value::Array(result)
            }
        } else if base[field].is_boolean() {
            out[field] = json!(value.as_bool().ok_or_else(invalid)?);
        } else {
            let max = match key {
                "brandName" => 80,
                "brandSlug" => 48,
                "skinId" => 64,
                "seoTitle" | "authHeroTitle" | "icpFilingNumber" => 200,
                _ if key.ends_with("ResourceId") => 128,
                _ => 2000,
            };
            let mut clean = text(
                value,
                max,
                matches!(
                    key,
                    "authHeroTitle" | "authHeroDescription" | "seoDescription"
                ),
            )?;
            if clean.is_empty()
                && matches!(key, "brandName" | "brandSlug" | "skinId" | "authHeroTitle")
            {
                continue;
            }
            if matches!(key, "brandSlug" | "skinId") {
                clean.make_ascii_lowercase();
                if !slug(&clean, max) {
                    return Err(invalid());
                }
            }
            if key.ends_with("ResourceId")
                && !clean
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            {
                return Err(invalid());
            }
            out[field] = json!(clean);
        }
    }
    Ok(out)
}

pub(super) fn selected(value: &Value) -> Value {
    let base = &CATALOG["settings"]["skinThemes"];
    value["skinThemes"]
        .as_array()
        .into_iter()
        .flatten()
        .chain(base.as_array().into_iter().flatten())
        .find(|theme| theme["id"] == value["skinId"])
        .unwrap_or(&base[0])
        .clone()
}
