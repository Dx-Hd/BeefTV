//! Offline, read-only projection of the team pi-durable 1.5 documents. No
//! session, command, tool, model, or billing state is recreated from a backup.
mod delta;
mod files;
mod state;
#[cfg(test)]
mod tests;

use super::{digest, error, is_legacy_session};
use crate::DbError;
use regex::Regex;
use serde_json::{Value, json};
use std::{collections::HashSet, path::Path, sync::LazyLock};

// The host's on-disk format tag is independent of the SDK package version.
const FORMAT: &str = "1.0.4";

struct Scope<'a> {
    team: &'a str,
    member: &'a str,
    canvas: &'a str,
    sid: &'a str,
    key: String,
    canvas_key: String,
}

impl<'a> Scope<'a> {
    fn new(team: &'a str, member: &'a str, canvas: &'a str, sid: &'a str) -> Result<Self, DbError> {
        let parts = [team, member, canvas];
        if !is_legacy_session(sid)
            || parts.iter().any(|s| {
                s.is_empty()
                    || s.trim() != *s
                    || s.encode_utf16().count() > 256
                    || s.bytes().any(|v| v < 32 || v == 127)
            })
        {
            return Err(error());
        }
        let key = digest(&serde_json::to_string(&parts).map_err(|_| error())?);
        Ok(Self {
            team,
            member,
            canvas,
            sid,
            key,
            canvas_key: digest(canvas)[..24].to_owned(),
        })
    }

    fn scoped(&self, v: &Value) -> bool {
        [
            ("teamId", self.team),
            ("memberId", self.member),
            ("canvasId", self.canvas),
            ("sessionId", self.sid),
        ]
        .into_iter()
        .all(|(key, expected)| v.get(key).is_none_or(|s| s == expected))
    }

    fn matches(&self, v: &Value) -> bool {
        v["version"] == FORMAT
            && v["sessionId"] == self.sid
            && v["canvasId"] == self.canvas
            && self.scoped(v)
    }
}

pub(super) async fn history(
    data_dir: &Path,
    team: &str,
    member: &str,
    canvas: &str,
    sid: &str,
) -> Result<Option<Vec<Value>>, DbError> {
    let scope = Scope::new(team, member, canvas, sid)?;
    let Some(snapshot) = files::snapshot(data_dir, &scope)? else {
        return Ok(None);
    };
    let state = state::load(&snapshot.db, &scope).await?;
    if files::snapshot(data_dir, &scope)?.as_ref() != Some(&snapshot) {
        return Err(error());
    }

    let turns = state["turns"].as_array().ok_or_else(error)?;
    let active = state.get("active").ok_or_else(error)?;
    let mut requests = HashSet::new();
    let mut ids = HashSet::new();
    let mut projected = Vec::new();
    for (item, running) in turns
        .iter()
        .map(|v| (v, false))
        .chain((!active.is_null()).then_some((active, true)))
    {
        let id = item["turnId"].as_str().ok_or_else(error)?;
        let request = item["requestId"].as_str().ok_or_else(error)?;
        let created = item["createdAt"].as_str().ok_or_else(error)?;
        if !scope.scoped(item)
            || id.len() != 48
            || !id.bytes().all(|c| matches!(c,b'0'..=b'9'|b'a'..=b'f'))
            || !(1..=128).contains(&request.len())
            || !request
                .bytes()
                .all(|v| v.is_ascii_alphanumeric() || matches!(v, b'_' | b'-'))
            || chrono::DateTime::parse_from_rfc3339(created).is_err()
            || !ids.insert(id)
            || !requests.insert(request)
        {
            return Err(error());
        }
        let user = item["userText"].as_str().ok_or_else(error)?;
        let reply = match item.get("reply") {
            None if running => "",
            Some(Value::String(text)) => text,
            _ => return Err(error()),
        };
        let cancelled = item["cancelled"] == true || (running && item["stopped"] == true);
        let (status, message, reason) = if running
            || item["status"] == "running"
            || item["errorReason"] == "turn_interrupted"
        {
            (
                "interrupted",
                Some("旧版回合已中断，仅供查阅。"),
                Some("turn_interrupted"),
            )
        } else if cancelled {
            ("cancelled", None, None)
        } else if !item["error"].is_null()
            || !item["errorReason"].is_null()
            || item.get("status").is_some_and(|v| v != "done")
        {
            (
                "failed",
                Some("旧版回合执行失败。"),
                Some("agent_run_failed"),
            )
        } else {
            ("done", None, None)
        };
        projected.push(
            json!({"turnId":id,"requestId":request,"sessionId":sid,"createdAt":created,
            "userText":public_text(user),"reply":public_text(reply),"status":status,
            "cancelled":cancelled,"error":message,"errorReason":reason}),
        );
    }
    Ok(Some(projected))
}

// A backup can contain raw pasted credentials or expiring source URLs, even
// inside a public text field. Never expose an undecoded error or SDK payload.
pub(super) fn public_text(text: &str) -> &str {
    static PRIVATE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
        r#"(?i)(?:\b(?:authorization|cookie|api[_ -]?key|access[_-]?token|refresh[_-]?token|secret(?:[_-]?key)?|token|password|passwd|signature)\b["']?\s*[:=：]"#,
        r"|\b(?:bearer|basic)\s+[a-z0-9._~+/=-]{4,}|\b(?:sk-|sk_|akid|akia|ghp_|eyJ)[a-z0-9_.-]{6,}",
        r"|-----BEGIN [^-]*PRIVATE KEY|(?:file|https?)://[^\s]*(?:\?|@)|file://|data:\S*;base64,",
        r"|https?://(?:localhost|127\.|10\.|192\.168\.|169\.254\.|172\.(?:1[6-9]|2\d|3[01])\.|\[::1\])",
        r"|(?:[a-z]:\\|/(?:home|root|users|private|var|etc)/))"
    )).expect("valid legacy privacy expression")
    });
    if PRIVATE.is_match(text) {
        "[已隐藏含敏感信息的内容]"
    } else {
        text
    }
}
