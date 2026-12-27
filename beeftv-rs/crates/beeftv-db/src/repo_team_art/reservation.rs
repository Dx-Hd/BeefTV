use super::receipts::{history, run_by_client, stored};
use super::*;
use crate::repo_team_ledger;

impl Prepared {
    pub fn confirmation(&self, actor: &Actor) -> Result<String> {
        let q = &self.quote;
        Ok(digest(go_json(&(
            &actor.team,
            &actor.member,
            &q.operation_id,
            &q.canvas_id,
            q.canvas_revision,
            &q.node_id,
            &q.source_node_id,
            &q.resource_id,
            &q.content_sha256,
            q.config_revision,
            &q.pricing,
            &self.request_sha256,
            &self.target_sha256,
            &self.headers_sha256,
        ))?))
    }

    // Rate revision, per-stage ceilings and the current asset are checked again under the writer lock.
    pub(super) async fn recheck(
        &self,
        db: &mut SqliteConnection,
        actor: &Actor,
        r: &Request,
    ) -> Result<String> {
        r.validate()?;
        let q = &self.quote;
        if q.operation_id != r.operation_id
            || q.canvas_id != r.canvas_id
            || q.canvas_revision != r.canvas_revision
            || q.node_id != r.node_id
            || q.source_node_id != r.source_node_id
            || q.pricing.model_key != r.model_key
            || q.pricing.stage != r.stage
            || q.pricing.points < 0
            || q.config_revision < 0
            || self.api_cost < 0
            || q.confirmation != self.confirmation(actor)?
        {
            return Err(Error::Changed);
        }
        let (row, doc) = canvas::read(db, &actor.team, &r.canvas_id).await?;
        let (id, title) = source(&doc, &r.node_id, &r.source_node_id)?;
        if row.revision != r.canvas_revision || id != q.resource_id {
            return Err(Error::Changed);
        }
        canvas::check_file(
            db,
            &actor.team,
            &id,
            &self.object_key,
            &self.etag,
            self.image_bytes,
        )
        .await?;
        let raw: String = sqlx::query_scalar(
            "SELECT value_json FROM system_settings WHERE key='generation_art_critique_point_rates'",
        )
        .fetch_optional(&mut *db)
        .await?
        .ok_or(Error::Mode)?;
        let rates: Value = serde_json::from_str(&raw).map_err(|_| Error::Changed)?;
        if rates["revision"] != q.pricing.rate_revision {
            return Err(Error::Changed);
        }
        let items = rates["items"].as_array().ok_or(Error::Mode)?;
        for name in STAGES {
            let mut rows = items
                .iter()
                .filter(|v| v["modelKey"] == r.model_key && v["stage"] == name);
            let rate = rows.next().ok_or(Error::Mode)?;
            if rows.next().is_some()
                || rate["maxOutputTokens"].as_i64() < Some(r.max_output_tokens)
                || rate["maxImageBytes"].as_i64() < Some(self.image_bytes)
                || rate["maxImagePixels"].as_i64() < Some(self.image_pixels)
            {
                return Err(Error::Mode);
            }
            if r.stage == name
                && (rate["maxRequestBytes"].as_i64() < Some(self.request_bytes)
                    || rate["pointsPerCall"] != q.pricing.points
                    || rate["apiCostMicros"] != self.api_cost)
            {
                return Err(Error::Changed);
            }
        }
        Ok(title)
    }
}

pub async fn validate_quote(pool: &SqlitePool, actor: &Actor, r: &Request, p: &Prepared) -> Result<()> {
    let mut tx = pool.begin().await?;
    actor.check(&mut tx, true).await?;
    let title = p.recheck(&mut tx, actor, r).await?;
    if r.index()? < 5 {
        return report::prompt(r, &title, &[]);
    }
    let run = run_by_client(&mut tx, &actor.team, r.run_id()?)
        .await?
        .ok_or(Error::Review)?;
    if !run.admissible(actor, r, &p.quote) {
        return Err(Error::Changed);
    }
    let prefix = history(&mut tx, &run, Some(&title)).await?;
    report::prompt(r, &title, &prefix.outputs)
}

impl Run {
    pub(super) fn admissible(&self, actor: &Actor, r: &Request, q: &Quote) -> bool {
        self.matches(r)
            && self.member_id == actor.member
            && self.status == "open"
            && self.resource_id == q.resource_id
            && self.content_sha256 == q.content_sha256
            && self.config_revision == q.config_revision
    }
}

async fn open(
    db: &mut SqliteConnection,
    actor: &Actor,
    r: &Request,
    q: &Quote,
    now: &str,
) -> Result<Run> {
    let client_id = r.run_id()?;
    if let Some(run) = run_by_client(db, &actor.team, client_id).await? {
        if !run.admissible(actor, r, q) {
            return Err(Error::Changed);
        }
        return Ok(run);
    }
    if r.index()? != 0 {
        return Err(Error::Review);
    }
    let occupied: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM dxtv_team_art_critique_runs
        WHERE team_id=? AND canvas_id=? AND node_id=? AND status IN ('open','review'))",
    )
    .bind(&actor.team)
    .bind(&r.canvas_id)
    .bind(&r.node_id)
    .fetch_one(&mut *db)
    .await?;
    if occupied {
        return Err(Error::Review);
    }
    sqlx::query("INSERT INTO dxtv_team_art_critique_runs(id,team_id,member_id,client_run_id,canvas_id,canvas_revision,
        node_id,source_node_id,resource_id,content_sha256,model_key,config_revision,status,created_at,updated_at)
        VALUES(?,?,?,?,?,?,?,?,?,?,?,?,'open',?,?)")
        .bind(Uuid::new_v4().to_string()).bind(&actor.team).bind(&actor.member).bind(client_id)
        .bind(&r.canvas_id).bind(r.canvas_revision).bind(&r.node_id).bind(&r.source_node_id)
        .bind(&q.resource_id).bind(&q.content_sha256).bind(&r.model_key).bind(q.config_revision)
        .bind(now).bind(now).execute(&mut *db).await?;
    run_by_client(db, &actor.team, client_id)
        .await?
        .ok_or(Error::Review)
}

pub async fn reserve(
    pool: &SqlitePool,
    actor: &Actor,
    r: &Request,
    p: &Prepared,
    confirmed: &Quote,
) -> Result<(Value, bool)> {
    if &p.quote != confirmed {
        return Err(Error::Changed);
    }
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    actor.check(&mut tx, true).await?;
    verify_schema(&mut tx).await?;
    if let Some((run, stage, view)) = stored(&mut tx, actor, r).await? {
        if stage.quote(&run) != *confirmed {
            return Err(Error::Collision);
        }
        return Ok((view, true));
    }
    let title = p.recheck(&mut tx, actor, r).await?;
    let q = &p.quote;
    let now = Utc::now().to_rfc3339();
    let run = open(&mut tx, actor, r, q, &now).await?;
    let prefix = history(&mut tx, &run, Some(&title)).await?;
    if prefix.outputs.len() != r.index()? || prefix.last.is_some_and(|(_, v)| v["state"] != "received") {
        return Err(Error::Review);
    }
    report::prompt(r, &title, &prefix.outputs)?;
    let charge = Uuid::new_v4().to_string();
    let task = Uuid::new_v4().to_string();
    let request_json = go_json(r)?;
    let request_hash = digest(&request_json);
    let occupied: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM dxtv_team_generation_charges WHERE team_id=? AND operation_id=?)",
    )
    .bind(&actor.team)
    .bind(&r.operation_id)
    .fetch_one(&mut *tx)
    .await?;
    if occupied {
        return Err(Error::Collision);
    }
    repo_team_ledger::reserve_art(&mut tx, &actor.team, &actor.member, &charge, q.pricing.points)
        .await?;
    let ids=crate::correlation::Ids::current();
    sqlx::query("INSERT INTO tasks(request_id,trace_id,id,user_id,project_id,type,status,stage,model,route_run,started_at,
        input_json,created_at,updated_at,progress,prompt,operation,provider,provider_request_id,result_json,text_draft,error,error_code,attempts)
        VALUES(?,?,?,?,?,'team_art_critique','art_critique_pending','审美批改阶段',?,1,?,'{}',?,?,0,'','','','','','','','',0)")
        .bind(&ids.request).bind(&ids.trace)
        .bind(&task).bind(&actor.team).bind(&r.canvas_id).bind(&r.model_key).bind(&now).bind(&now).bind(&now)
        .execute(&mut *tx).await?;
    sqlx::query("INSERT INTO dxtv_team_generation_charges(id,team_id,member_id,operation_id,request_hash,canvas_id,
        node_id,task_id,route_run,status,kind,model_key,resolution,duration_ms,points,points_per_second,api_cost_micros,
        api_cost_micros_per_sec,rate_revision,config_revision,canvas_revision,created_at,updated_at)
        VALUES(?,?,?,?,?,?,?,?,1,'reserved','art-critique',?,'',0,?,0,?,0,?,?,?,?,?)")
        .bind(&charge).bind(&actor.team).bind(&actor.member).bind(&r.operation_id).bind(&request_hash).bind(&r.canvas_id)
        .bind(&r.node_id).bind(&task).bind(&r.model_key).bind(q.pricing.points).bind(p.api_cost).bind(q.pricing.rate_revision)
        .bind(q.config_revision).bind(r.canvas_revision).bind(&now).bind(&now).execute(&mut *tx).await?;
    let fingerprint =
        repo_team_ledger::charge_fingerprint(&mut tx, &charge, &actor.team, &actor.member).await?;
    sqlx::query("INSERT INTO dxtv_team_art_critique_stages(id,team_id,member_id,run_id,name,operation_id,request_json,
        request_hash,request_sha256,target_sha256,headers_sha256,confirmation,rate_revision,points,charge_id,
        charge_fingerprint,task_id,state,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,'ready',?,?)")
        .bind(Uuid::new_v4().to_string()).bind(&actor.team).bind(&actor.member).bind(&run.id).bind(&r.stage)
        .bind(&r.operation_id).bind(&request_json).bind(&request_hash).bind(&p.request_sha256).bind(&p.target_sha256)
        .bind(&p.headers_sha256).bind(&q.confirmation).bind(q.pricing.rate_revision).bind(q.pricing.points)
        .bind(&charge).bind(&fingerprint).bind(&task).bind(&now).bind(&now).execute(&mut *tx).await?;
    let (_, _, view) = stored(&mut tx, actor, r).await?.ok_or(Error::Review)?;
    tx.commit().await?;
    Ok((view, false))
}
