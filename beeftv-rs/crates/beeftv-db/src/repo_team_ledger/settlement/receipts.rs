//! Go v59 文本与转写回执。只核验已持久化的报价、扣费和响应，不发起上游请求。

use super::{Result, Review, has_table};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use sqlx::{FromRow, SqliteConnection};

// 与 Go encoding/json 的字符串转义和结构体字段顺序一致。
fn go_digest(raw: &str) -> String {
    let wire = raw
        .replace('&', "\\u0026")
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    hex::encode(Sha256::digest(wire.as_bytes()))
}

pub(crate) async fn charge_fingerprint(
    db: &mut SqliteConnection,
    id: &str,
    team: &str,
    member: &str,
) -> Result<String> {
    let (raw,skill,character):(String,String,String)=sqlx::query_as(
        "SELECT json_object(
          'ID',id,'TeamID',team_id,'MemberID',member_id,'TaskID',task_id,
          'OperationID',operation_id,'CanvasID',canvas_id,'NodeID',node_id,'RequestHash',request_hash,
          'Kind',kind,'ModelKey',model_key,'Resolution',resolution,'Quality',quality,'AspectRatio',aspect_ratio,
          'ImageReferences',image_reference_key,'MediaReferences',media_reference_snapshot,
          'AudioVoice',audio_voice,'AudioFormat',audio_format,'AudioSpeed',audio_speed,
          'AudioPitch',audio_pitch,'AudioVolume',audio_volume,'RouteRun',route_run,
          'HasMask',json(iif(has_mask,'true','false')),
          'Transparent',json(iif(transparent_background,'true','false')),
          'GenerateAudio',json(iif(generate_audio,'true','false')),
          'TextCharacters',text_characters,'PointsPerThousand',points_per_thousand,
          'APICostMicrosPerThousand',api_cost_micros_per_thousand,'DurationMs',duration_ms,
          'PointsPerSecond',points_per_second,'APICostMicrosPerSec',api_cost_micros_per_sec,
          'Points',points,'APICost',api_cost_micros,'RateRevision',rate_revision,
          'ConfigRevision',config_revision,'CanvasRevision',canvas_revision),
          media_skill_proof_hash,media_character_proof_hash
         FROM dxtv_team_generation_charges WHERE id=? AND team_id=? AND member_id=?",
    ).bind(id).bind(team).bind(member).fetch_one(db).await?;
    let mut hash = go_digest(&raw);
    for (key, value) in [("Skill", skill), ("Character", character)] {
        if !value.is_empty() {
            hash = go_digest(&format!(
                r#"{{"Charge":"{hash}","{key}":{}}}"#,
                serde_json::Value::String(value)
            ));
        }
    }
    Ok(hash)
}

#[derive(FromRow)]
struct Receipt {
    charge_fingerprint: String,
    state: String,
    result_json: String,
    saved: String,
    quote_id: String,
    quote_fingerprint: String,
}

async fn valid_quote(db: &mut SqliteConnection, row: &Review, receipt: &Receipt) -> Result<bool> {
    if !has_table(db, "team_transcription_quotes").await? {
        return Ok(false);
    }
    let c = &row.charge;
    let expires:Option<String>=sqlx::query_scalar(
        "SELECT CAST(expires_at AS TEXT) FROM team_transcription_quotes WHERE id=? AND team_id=? AND member_id=?
        AND canvas_id=? AND node_id=? AND points=? AND model_id=? AND rate_revision=? AND catalog_revision=? AND canvas_revision=?",
    ).bind(&receipt.quote_id).bind(&c.team_id).bind(&c.member_id).bind(&c.canvas_id)
        .bind(&c.node_id).bind(c.points).bind(&c.model_key).bind(c.rate_revision).bind(c.config_revision)
        .bind(c.canvas_revision).fetch_optional(&mut *db).await?;
    let Some(time) = expires.and_then(|s| s.parse::<DateTime<Utc>>().ok()) else {
        return Ok(false);
    };
    let stamp = time.to_rfc3339_opts(SecondsFormat::Nanos, true);
    let canonical = format!(
        "{}Z",
        stamp
            .trim_end_matches('Z')
            .trim_end_matches('0')
            .trim_end_matches('.')
    );
    let raw:String=sqlx::query_scalar(
        "SELECT json_object('ID',id,'TeamID',team_id,'MemberID',member_id,'OperationID',operation_id,
            'CanvasID',canvas_id,'NodeID',node_id,'ResourceID',resource_id,'CanvasRevision',canvas_revision,
            'ResourceFingerprint',resource_fingerprint,'SourceSHA256',source_sha256,'AudioSHA256',audio_sha256,
            'AudioSamples',audio_samples,'Language',language,'ModelID',model_id,
            'ConnectionFingerprint',connection_fingerprint,'TargetFingerprint',target_fingerprint,
            'CatalogRevision',catalog_revision,'RateRevision',rate_revision,
            'PointsPerMinute',points_per_minute,'Points',points,'ExpiresAt',?,
            'CreatedAt','0001-01-01T00:00:00Z') FROM team_transcription_quotes
         WHERE id=? AND team_id=? AND member_id=?",
    ).bind(canonical).bind(&receipt.quote_id).bind(&c.team_id).bind(&c.member_id).fetch_one(db).await?;
    Ok(go_digest(&raw) == receipt.quote_fingerprint)
}

#[derive(Deserialize, PartialEq, Eq)]
struct Transcript {
    segments: Vec<Segment>,
    #[serde(default)]
    srt: String,
    #[serde(default)]
    language: String,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct Segment {
    start_ms: i64,
    end_ms: i64,
    text: String,
}

fn matched(kind: &str, saved: &str, receipt: &str) -> bool {
    if kind == "transcription" {
        let Ok(left) = serde_json::from_str::<Transcript>(saved) else {
            return false;
        };
        return !left.segments.is_empty()
            && serde_json::from_str::<Transcript>(receipt).is_ok_and(|right| left == right);
    }
    let Ok(left) = serde_json::from_str::<serde_json::Value>(saved) else {
        return false;
    };
    let Ok(right) = serde_json::from_str::<serde_json::Value>(receipt) else {
        return false;
    };
    left["mode"] == "text"
        && right["mode"] == "text"
        && left["text"] == right["text"]
        && left["text"].as_str().is_some_and(|s| !s.trim().is_empty())
}

pub(super) async fn verdict(
    db: &mut SqliteConnection,
    row: &Review,
) -> Result<Option<&'static str>> {
    let c = &row.charge;
    let transcription = c.kind == "transcription";
    let table = if transcription {
        "team_transcription_submissions"
    } else {
        "dxtv_team_text_submissions"
    };
    if !has_table(db, table).await?
        || (transcription && !has_table(db, "team_transcription_quotes").await?)
    {
        return Ok(None);
    }
    let quotes = if transcription {
        "s.quote_id,s.quote_fingerprint"
    } else {
        "'' quote_id,'' quote_fingerprint"
    };
    let scope = if transcription {
        "AND s.member_id=c.member_id AND s.canvas_id=c.canvas_id AND s.node_id=c.node_id AND s.request_hash=c.request_hash
         AND EXISTS(SELECT 1 FROM team_transcription_quotes q WHERE q.id=s.quote_id AND q.team_id=s.team_id
         AND q.member_id=s.member_id AND q.operation_id=s.operation_id)"
    } else {
        ""
    };
    let receipt=sqlx::query_as::<_,Receipt>(&format!(
        "SELECT s.charge_fingerprint,s.state,COALESCE(s.result_json,'') result_json,COALESCE(t.result_json,'') saved,{quotes}
         FROM {table} s JOIN dxtv_team_generation_charges c ON s.charge_id=c.id AND s.team_id=c.team_id
         JOIN tasks t ON t.id=s.task_id AND t.user_id=c.team_id AND t.project_id=c.canvas_id
         WHERE s.task_id=c.task_id AND s.route_run=c.route_run AND s.send_token='' AND
         c.id=? AND c.team_id=? AND c.member_id=? {scope}",
    )).bind(&c.id).bind(&c.team_id).bind(&c.member_id).fetch_optional(&mut *db).await?;
    let Some(receipt) = receipt else {
        return Ok(None);
    };
    if receipt.charge_fingerprint != charge_fingerprint(db, &c.id, &c.team_id, &c.member_id).await?
        || (transcription && !valid_quote(db, row, &receipt).await?)
    {
        return Ok(None);
    }
    if row.task_status == "succeeded" {
        return Ok((receipt.state == "received"
            && matched(&c.kind, &receipt.saved, &receipt.result_json))
        .then_some("settled"));
    }
    if !matches!(receipt.state.as_str(), "ready" | "not_sent")
        || !row.provider_request_id.is_empty()
        || !has_table(db, "route_attempts").await?
        || !has_table(db, "api_call_logs").await?
    {
        return Ok(None);
    }
    let sent: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM route_attempts WHERE task_id=? AND route_run=?
            AND (dispatch_state IN ('accepted','submission_unknown') OR provider_request_id<>'')) OR
         EXISTS(SELECT 1 FROM api_call_logs WHERE task_id=? AND user_id=? AND method='POST'
            AND (status_code>0 OR provider_request_id<>''))",
    )
    .bind(&c.task_id)
    .bind(row.route_run)
    .bind(&c.task_id)
    .bind(&c.team_id)
    .fetch_one(db)
    .await?;
    Ok((!sent).then_some("refunded"))
}
