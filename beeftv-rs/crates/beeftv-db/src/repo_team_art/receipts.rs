use super::*;
use crate::repo_team_ledger;

pub(super) fn payload(response: &Value, stage: &str) -> Result<Value> {
    let calls = response["toolCalls"].as_array().ok_or(Error::Review)?;
    let raw = match calls.as_slice() {
        [] => response["content"].as_str(),
        [call]
            if call["type"] == "function"
                && call["function"]["name"] == stage
                && call["id"].as_str().is_some_and(|s| !s.is_empty()) =>
        {
            call["function"]["arguments"].as_str()
        }
        _ => None,
    }
    .filter(|s| s.len() <= 1 << 20)
    .ok_or(Error::Review)?;
    serde_json::from_str::<Value>(raw)
        .ok()
        .filter(Value::is_object)
        .ok_or(Error::Review)
}

pub(super) async fn run_by_client(
    db: &mut SqliteConnection,
    team: &str,
    id: &str,
) -> Result<Option<Run>> {
    Ok(
        sqlx::query_as("SELECT * FROM dxtv_team_art_critique_runs WHERE team_id=? AND client_run_id=?")
            .bind(team)
            .bind(id)
            .fetch_optional(db)
            .await?,
    )
}

impl Run {
    pub(super) fn matches(&self, request: &Request) -> bool {
        request.run_id().ok() == Some(self.client_run_id.as_str())
            && request.canvas_id == self.canvas_id
            && request.canvas_revision == self.canvas_revision
            && request.node_id == self.node_id
            && request.source_node_id == self.source_node_id
            && request.model_key == self.model_key
    }
}

impl Stage {
    fn original(&self, run: &Run) -> Result<Request> {
        let request: Request = serde_json::from_str(&self.request_json).map_err(|_| Error::Review)?;
        if self.member_id != run.member_id
            || self.team_id != run.team_id
            || self.run_id != run.id
            || !run.matches(&request)
            || request.operation_id != self.operation_id
            || request.stage != self.name
            || request.validate().is_err()
            || digest(&self.request_json) != self.request_hash
            || self.confirmation.len() != 64
            || self.points < 0
        {
            return Err(Error::Review);
        }
        Ok(request)
    }

    pub(super) fn quote(&self, run: &Run) -> Quote {
        Quote {
            operation_id: self.operation_id.clone(),
            canvas_id: run.canvas_id.clone(),
            node_id: run.node_id.clone(),
            source_node_id: run.source_node_id.clone(),
            resource_id: run.resource_id.clone(),
            canvas_revision: run.canvas_revision,
            config_revision: run.config_revision,
            content_sha256: run.content_sha256.clone(),
            confirmation: self.confirmation.clone(),
            pricing: Price {
                model_key: run.model_key.clone(),
                stage: self.name.clone(),
                rate_revision: self.rate_revision,
                points: self.points,
            },
        }
    }

    pub(super) async fn view(&self, db: &mut SqliteConnection, run: &Run) -> Result<Value> {
        let (charge,task)=sqlx::query_as::<_,(String,String)>(
            "SELECT c.status,t.status FROM dxtv_team_generation_charges c JOIN tasks t ON t.id=c.task_id
            AND t.user_id=c.team_id AND t.project_id=c.canvas_id AND t.type='team_art_critique' AND t.route_run=c.route_run
            WHERE c.id=? AND c.team_id=? AND c.member_id=? AND c.task_id=? AND c.operation_id=? AND c.kind='art-critique'
            AND c.request_hash=? AND c.points=? AND c.rate_revision=? AND c.canvas_id=? AND c.canvas_revision=?
            AND c.config_revision=? AND c.model_key=? AND c.node_id=? AND c.route_run=1")
            .bind(&self.charge_id).bind(&run.team_id).bind(&run.member_id).bind(&self.task_id)
            .bind(&self.operation_id).bind(&self.request_hash).bind(self.points).bind(self.rate_revision)
            .bind(&run.canvas_id).bind(run.canvas_revision).bind(run.config_revision).bind(&run.model_key).bind(&run.node_id)
            .fetch_optional(&mut *db).await?.ok_or(Error::Review)?;
        if (self.state == "sending") == self.send_token.is_empty()
            || repo_team_ledger::charge_fingerprint(db, &self.charge_id, &run.team_id, &run.member_id)
                .await?
                != self.charge_fingerprint
        {
            return Err(Error::Review);
        }
        let mut view = json!({"operationId":self.operation_id,"stage":self.name,"state":self.state,"points":self.points,
            "confirmation":self.confirmation,"resourceId":run.resource_id,"contentSha256":run.content_sha256,
            "canvasRevision":run.canvas_revision,"configRevision":run.config_revision});
        match (self.state.as_str(), charge.as_str(), task.as_str()) {
            ("ready" | "sending" | "unknown", "reserved", "art_critique_pending")
            | ("not_sent", "refunded", "cancelled") => {
                if !self.response_json.is_empty() || !self.response_sha256.is_empty() {
                    return Err(Error::Review);
                }
            }
            ("received", "settled", "succeeded")
                if digest(&self.response_json) == self.response_sha256 =>
            {
                view["response"] =
                    serde_json::from_str(&self.response_json).map_err(|_| Error::Review)?;
                payload(&view["response"], &self.name)?;
            }
            _ => return Err(Error::Review),
        }
        Ok(view)
    }

    pub(super) async fn mutable(&self, db: &mut SqliteConnection) -> Result<()> {
        let held: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM rs_legacy_holds WHERE owner_id=?
            AND ((kind='charge' AND identity=?) OR (kind='task' AND identity=?)))",
        )
        .bind(&self.team_id)
        .bind(&self.charge_id)
        .bind(&self.task_id)
        .fetch_one(db)
        .await?;
        if held {
            return Err(Error::Review);
        }
        Ok(())
    }
}

pub(super) async fn stored(
    db: &mut SqliteConnection,
    actor: &Actor,
    r: &Request,
) -> Result<Option<(Run, Stage, Value)>> {
    let Some(stage) = sqlx::query_as::<_, Stage>(
        "SELECT * FROM dxtv_team_art_critique_stages WHERE team_id=? AND operation_id=?",
    )
    .bind(&actor.team)
    .bind(&r.operation_id)
    .fetch_optional(&mut *db)
    .await?
    else {
        return Ok(None);
    };
    if stage.member_id != actor.member {
        return Err(Error::Collision);
    }
    let run = run_by_client(db, &actor.team, r.run_id()?)
        .await?
        .ok_or(Error::Collision)?;
    if stage.run_id != run.id || stage.original(&run)? != *r {
        return Err(Error::Collision);
    }
    let receipt = stage.view(db, &run).await?;
    Ok(Some((run, stage, receipt)))
}

pub async fn lookup(
    pool: &SqlitePool,
    actor: &Actor,
    r: &Request,
    submitted: Option<&Quote>,
) -> Result<Option<Value>> {
    r.validate()?;
    let mut tx = pool.begin().await?;
    actor.check(&mut tx, submitted.is_some()).await?;
    let Some((run, stage, view)) = stored(&mut tx, actor, r).await? else {
        return Ok(None);
    };
    if submitted.is_some_and(|quote| *quote != stage.quote(&run)) {
        return Err(Error::Collision);
    }
    Ok(Some(view))
}

pub(super) struct History {
    pub outputs: Vec<Value>,
    pub last: Option<(Request, Value)>,
}

/// Read an ordered prefix, accepting an unreturned stage only at the end.
pub(super) async fn history(
    db: &mut SqliteConnection,
    run: &Run,
    title: Option<&str>,
) -> Result<History> {
    let mut stages: Vec<Stage> =
        sqlx::query_as("SELECT * FROM dxtv_team_art_critique_stages WHERE run_id=? LIMIT 10")
            .bind(&run.id)
            .fetch_all(&mut *db)
            .await?;
    stages.sort_by_key(|s| STAGES.iter().position(|v| *v == s.name));
    let mut original_title = title.map(str::to_owned);
    let mut result = History {
        outputs: vec![],
        last: None,
    };
    for (i, stage) in stages.iter().enumerate() {
        if STAGES.get(i).copied() != Some(stage.name.as_str()) || result.outputs.len() != i {
            return Err(Error::Review);
        }
        let r = stage.original(run)?;
        if original_title.is_none() {
            original_title = Some(report::original_title(&r)?.into());
        }
        report::prompt(
            &r,
            original_title.as_deref().ok_or(Error::Review)?,
            &result.outputs,
        )?;
        let receipt = stage.view(db, run).await?;
        if stage.state == "received" {
            result.outputs.push(payload(&receipt["response"], &stage.name)?);
        }
        result.last = Some((r, receipt));
    }
    Ok(result)
}

pub async fn active(pool: &SqlitePool, actor: &Actor, canvas: &str, node: &str) -> Result<Value> {
    let mut tx = pool.begin().await?;
    actor.check(&mut tx, false).await?;
    verify_schema(&mut tx).await?;
    let runs: Vec<Run> = sqlx::query_as(
        "SELECT * FROM dxtv_team_art_critique_runs
        WHERE team_id=? AND canvas_id=? AND node_id=? AND status IN ('open','review') LIMIT 2",
    )
    .bind(&actor.team)
    .bind(canvas)
    .bind(node)
    .fetch_all(&mut *tx)
    .await?;
    let run = match runs.as_slice() {
        [] => return Ok(json!({"state":"missing","configRevision":0})),
        [run] if run.member_id == actor.member => run,
        [_] => return Err(Error::Forbidden),
        _ => return Err(Error::Review),
    };
    let (request, receipt) = history(&mut tx, run, None).await?.last.ok_or(Error::Review)?;
    Ok(
        json!({"state":run.status,"runId":run.client_run_id,"canvasId":canvas,"canvasRevision":run.canvas_revision,
        "nodeId":node,"sourceNodeId":run.source_node_id,"resourceId":run.resource_id,
        "contentSha256":run.content_sha256,"modelKey":run.model_key,"configRevision":run.config_revision,
        "request":request,"receipt":receipt}),
    )
}
