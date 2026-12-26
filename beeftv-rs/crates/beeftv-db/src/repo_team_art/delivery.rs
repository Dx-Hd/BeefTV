use super::receipts::{history, run_by_client};
use super::*;
use crate::models::{CanvasProjectRow, ResourceRow};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Delivery {
    pub run_id: String,
    pub canvas_id: String,
    pub canvas_revision: i64,
    pub node_id: String,
    pub source_node_id: String,
    pub resource_id: String,
    pub content_sha256: String,
    pub state: Value,
}

fn receipt(run: &Run, replayed: bool) -> Value {
    json!({"runId":run.client_run_id,"canvasId":run.canvas_id,"nodeId":run.node_id,
        "revision":run.canvas_revision+1,"replayed":replayed})
}

impl Delivery {
    async fn original(&self, db: &mut SqliteConnection, actor: &Actor) -> Result<Run> {
        actor.check(db, true).await?;
        verify_schema(db).await?;
        if !valid(&self.run_id, 80)
            || self.content_sha256.len() != 64
            || self.canvas_revision < 1
            || self.state.to_string().len() > 1 << 20
        {
            return Err(Error::Invalid);
        }
        let run = run_by_client(db, &actor.team, &self.run_id)
            .await?
            .ok_or(Error::Missing)?;
        if run.member_id != actor.member
            || run.canvas_id != self.canvas_id
            || run.canvas_revision != self.canvas_revision
            || run.node_id != self.node_id
            || run.source_node_id != self.source_node_id
            || run.resource_id != self.resource_id
            || run.content_sha256 != self.content_sha256
        {
            return Err(Error::Changed);
        }
        if run.status != "open"
            && (run.status != "delivered"
                || run.delivery_sha256 != digest(go_json(&self.state)?)
                || run.delivered_revision != run.canvas_revision + 1)
        {
            return Err(Error::Review);
        }
        Ok(run)
    }
}

pub async fn delivered(pool: &SqlitePool, actor: &Actor, request: &Delivery) -> Result<Option<Value>> {
    let mut tx = pool.begin().await?;
    let run = request.original(&mut tx, actor).await?;
    Ok((run.status == "delivered").then(|| receipt(&run, true)))
}

async fn proven(db: &mut SqliteConnection, run: &Run, title: Option<&str>, state: &Value) -> Result<()> {
    let history = history(db, run, title).await?;
    if !history.last.is_some_and(|(_, v)| v["state"] == "received") {
        return Err(Error::Review);
    }
    report::verify(run, &history.outputs, state)
}

pub async fn apply(
    pool: &SqlitePool,
    actor: &Actor,
    request: &Delivery,
    resource: &ResourceRow,
    sha: &str,
) -> Result<(Value, Option<CanvasProjectRow>)> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let run = request.original(&mut tx, actor).await?;
    if run.status == "delivered" {
        return Ok((receipt(&run, true), None));
    }
    let (mut row, mut doc) = canvas::read(&mut tx, &actor.team, &run.canvas_id).await?;
    let (id, title) = source(&doc, &run.node_id, &run.source_node_id)?;
    if row.revision != run.canvas_revision
        || id != run.resource_id
        || id != resource.id
        || resource.user_id != actor.team
        || run.content_sha256 != sha
    {
        return Err(Error::Changed);
    }
    canvas::check_file(
        &mut tx,
        &actor.team,
        &id,
        &resource.object_key,
        &resource.etag,
        resource.size,
    )
    .await?;
    proven(&mut tx, &run, Some(&title), &request.state).await?;
    let node = doc["nodes"]
        .as_array_mut()
        .and_then(|v| v.iter_mut().find(|v| v["id"] == run.node_id))
        .ok_or(Error::Changed)?;
    if !node["metadata"].is_null() && !node["metadata"].is_object() {
        return Err(Error::Changed);
    }
    node["metadata"]["artCritique"] = request.state.clone();
    let now = Utc::now().to_rfc3339();
    doc["revision"] = json!(run.canvas_revision + 1);
    doc["updatedAt"] = json!(now);
    crate::repo_team_canvas::capture(&mut tx, &row, &now, false).await?;
    row.payload_json = doc.to_string();
    let saved = sqlx::query(
        "UPDATE canvas_projects SET payload_json=?,updated_at=?,revision=revision+1
        WHERE id=? AND user_id=? AND revision=?",
    )
    .bind(&row.payload_json)
    .bind(&now)
    .bind(&row.id)
    .bind(&actor.team)
    .bind(row.revision)
    .execute(&mut *tx)
    .await?;
    if saved.rows_affected() != 1 {
        return Err(Error::Changed);
    }
    let marked = sqlx::query(
        "UPDATE dxtv_team_art_critique_runs SET status='delivered',delivery_sha256=?,
        delivered_revision=?,updated_at=? WHERE id=? AND team_id=? AND member_id=? AND status='open'",
    )
    .bind(digest(go_json(&request.state)?))
    .bind(row.revision + 1)
    .bind(&now)
    .bind(&run.id)
    .bind(&actor.team)
    .bind(&actor.member)
    .execute(&mut *tx)
    .await?;
    if marked.rows_affected() != 1 {
        return Err(Error::Review);
    }
    row.updated_at = now;
    row.revision += 1;
    tx.commit().await?;
    Ok((receipt(&run, false), Some(row)))
}

/// The API also re-reads the actual local/R2 object when this returns a source.
/// A digest mismatch marks the original report stale, without discarding it.
pub async fn verification(
    pool: &SqlitePool,
    actor: &Actor,
    canvas: &str,
    node: &str,
) -> Result<(Value, Option<(String, String)>)> {
    let mut tx = pool.begin().await?;
    actor.check(&mut tx, false).await?;
    verify_schema(&mut tx).await?;
    let (row, doc) = canvas::read(&mut tx, &actor.team, canvas).await?;
    let mut nodes = doc["nodes"]
        .as_array()
        .ok_or(Error::Changed)?
        .iter()
        .filter(|v| v["id"] == node);
    let n = nodes.next().ok_or(Error::Changed)?;
    if nodes.next().is_some() || n["type"] != "ai-art-critique" {
        return Err(Error::Mode);
    }
    let state = &n["metadata"]["artCritique"];
    let mut v =
        json!({"status":"missing","canvasId":canvas,"nodeId":node,"canvasRevision":row.revision});
    if state.is_null() {
        return Ok((v, None));
    }
    v["status"] = json!("unverified");
    let Some(id) = state["lastRunId"].as_str().filter(|id| valid(id, 80)) else {
        return Ok((v, None));
    };
    let Some(run) = run_by_client(&mut tx, &actor.team, id).await? else {
        return Ok((v, None));
    };
    if run.status != "delivered"
        || run.node_id != node
        || run.canvas_id != canvas
        || run.source_node_id != state["sourceNodeId"]
        || run.delivered_revision != run.canvas_revision + 1
        || row.revision < run.delivered_revision
        || digest(go_json(state)?) != run.delivery_sha256
    {
        return Ok((v, None));
    }
    match proven(&mut tx, &run, None, state).await {
        Ok(()) => (),
        Err(Error::Invalid | Error::Review | Error::Collision | Error::Changed) => return Ok((v, None)),
        Err(e) => return Err(e),
    }
    v["runId"] = json!(id);
    v["deliveredRevision"] = json!(run.delivered_revision);
    v["stateSha256"] = json!(run.delivery_sha256);
    v["verifiedState"] = state.clone();
    if source(&doc, node, &run.source_node_id).is_ok_and(|(id, _)| id == run.resource_id) {
        v["status"] = json!("verified");
        Ok((v, Some((run.resource_id, run.content_sha256))))
    } else {
        v["status"] = json!("stale");
        Ok((v, None))
    }
}
