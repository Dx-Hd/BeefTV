//! Read-only Go v59 receipts. No state transitions, reservation repairs or model dispatch.
use super::{Result, digest, error};
use crate::{models::TeamMemberRow, repo_team_ledger::charge_fingerprint};
use serde_json::{Value, json};
use sqlx::{FromRow, SqliteConnection};

#[derive(FromRow)]
struct Evidence {
    call_id: String,
    state: String,
    charge_id: String,
    model_key: String,
    points: i64,
    charge_status: String,
    charge_fingerprint: String,
    response_hash: String,
    response_type: String,
    response_body: String,
}

pub(super) async fn models(
    db: &mut SqliteConnection,
    m: &TeamMemberRow,
    canvas: &str,
    turn: &str,
) -> Result<(Vec<Value>, String)> {
    let expected: i64 =
        sqlx::query_scalar("SELECT count(*) FROM dxtv_team_assistant_model_calls WHERE turn_id=?")
            .bind(turn)
            .fetch_one(&mut *db)
            .await?;
    if expected == 0 {
        return Ok((vec![], String::new()));
    }
    let records:Vec<Evidence>=sqlx::query_as(
        "SELECT c.call_id,c.state,c.charge_id,g.model_key,g.points,g.status charge_status,
           s.charge_fingerprint,coalesce(c.response_hash,'') response_hash,
           coalesce(c.response_type,'') response_type,coalesce(c.response_body,'') response_body
         FROM dxtv_team_assistant_model_calls c
         JOIN dxtv_team_assistant_model_proposals p ON p.turn_id=c.turn_id AND p.call_id=c.call_id AND p.state='reserved'
         JOIN dxtv_team_generation_charges g ON g.id=c.charge_id AND g.task_id=c.task_id AND g.kind='text'
           AND g.team_id=c.team_id AND g.member_id=c.member_id AND g.canvas_id=c.canvas_id
           AND g.points=p.points AND g.model_key=p.model_key AND g.rate_revision=p.rate_revision
           AND g.config_revision=p.config_revision AND g.canvas_revision=p.canvas_revision AND g.request_hash=p.request_fingerprint
         JOIN dxtv_team_text_submissions s ON s.task_id=c.task_id AND s.charge_id=c.charge_id AND s.team_id=c.team_id
           AND s.state=c.state AND s.route_run=g.route_run AND s.max_output_tokens=p.max_output_tokens
           AND s.input_fingerprint=p.input_fingerprint AND s.request_fingerprint=p.request_fingerprint
           AND s.target_fingerprint=p.target_fingerprint AND s.header_fingerprint=p.header_fingerprint
         WHERE c.turn_id=? AND c.team_id=? AND c.member_id=? AND c.canvas_id=?
           AND (c.state<>'sending' OR (c.send_token<>'' AND c.send_token=s.send_token))
           AND (c.state<>'received' OR length(CAST(c.response_body AS BLOB)) BETWEEN 1 AND 4194304)
         ORDER BY c.created_at,c.call_id",
    ).bind(turn).bind(&m.team_id).bind(&m.id).bind(canvas).fetch_all(&mut *db).await?;
    if records.len() as i64 != expected {
        return Err(error());
    }
    let mut public = Vec::with_capacity(records.len());
    let mut reply = String::new();
    for call in records {
        let fingerprint = charge_fingerprint(db, &call.charge_id, &m.team_id, &m.id)
            .await
            .map_err(|_| error())?;
        if fingerprint != call.charge_fingerprint {
            return Err(error());
        }
        match (call.state.as_str(), call.charge_status.as_str()) {
            ("received", "settled") if digest(&call.response_body) == call.response_hash => {
                reply = stream_reply(&call.response_type, &call.response_body).ok_or_else(error)?;
            }
            ("not_sent", "refunded") | ("ready" | "sending" | "unknown", "reserved") => (),
            _ => return Err(error()),
        }
        public.push(
            json!({"callId":call.call_id,"modelKey":call.model_key,"points":call.points,
            "state":call.state,"chargeStatus":call.charge_status}),
        );
    }
    Ok((public, super::durable::public_text(&reply).to_owned()))
}

pub(super) async fn proposals(db: &mut SqliteConnection, turn: &str) -> Result<Vec<Value>> {
    type Quote = (String, String, i64, i64, i64, i64, i64, String);
    let rows:Vec<Quote>=sqlx::query_as(
        "SELECT call_id,model_key,canvas_revision,config_revision,rate_revision,points,max_output_tokens,state
         FROM dxtv_team_assistant_model_proposals WHERE turn_id=? ORDER BY created_at,call_id",
    ).bind(turn).fetch_all(db).await?;
    Ok(rows.into_iter().map(|(call,model,canvas,config,rate,points,tokens,state)|json!({
        "callId":call,"modelKey":model,"canvasRevision":canvas,"configRevision":config,"rateRevision":rate,
        "points":points,"maxOutputTokens":tokens,"state":state,"readOnly":true
    })).collect())
}

// Mirror the Go stream completion contract; never publish provider metadata,
// partial SSE output, credentials or tool payloads as assistant text.
fn stream_reply(content_type: &str, raw: &str) -> Option<String> {
    if !content_type
        .split(';')
        .next()?
        .trim()
        .eq_ignore_ascii_case("text/event-stream")
        || raw.is_empty()
        || raw.len() > 4 << 20
    {
        return None;
    }
    let mut text = String::new();
    let mut lines = Vec::new();
    let mut finish = false;
    let mut done = false;
    for line in raw.lines() {
        if line.len() >= 1 << 20 {
            return None;
        }
        if let Some(data) = line.strip_prefix("data:") {
            lines.push(data.strip_prefix(' ').unwrap_or(data));
        } else if line.is_empty() && !lines.is_empty() {
            if done {
                return None;
            }
            let payload = lines.join("\n");
            lines.clear();
            if payload == "[DONE]" {
                done = true;
                continue;
            }
            let event: Value = serde_json::from_str(&payload).ok()?;
            if let Some(choices) = event["choices"].as_array() {
                for choice in choices {
                    if choice["finish_reason"]
                        .as_str()
                        .is_some_and(|s| !s.is_empty())
                    {
                        finish = true
                    }
                    if choice["index"].as_i64().unwrap_or(0) == 0
                        && let Some(s) = choice["delta"]["content"].as_str()
                    {
                        text.push_str(s);
                    }
                }
            }
        }
    }
    (finish && done && lines.is_empty()).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stream_requires_a_finished_choice_and_terminated_done() {
        let valid = "data: {\"choices\":[{\"delta\":{\"content\":\"回执\"},\"finish_reason\":\"stop\"}]}\r\n\r\ndata: [DONE]\r\n\r\n";
        let mime = "text/event-stream; charset=utf-8";
        assert_eq!(stream_reply(mime, valid).as_deref(), Some("回执"));
        for invalid in [
            valid.trim_end().to_owned(),
            valid.replace("stop", ""),
            valid.replace("[DONE]", "{}"),
            format!("{valid}{valid}"),
        ] {
            assert!(stream_reply(mime, &invalid).is_none());
        }
    }
}
