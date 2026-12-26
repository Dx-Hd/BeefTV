//! 单一执行者租约和项目状态。代次防止旧标签在被接管后提交。
use super::*;
use crate::repo_canvas;
use sqlx::types::Json;

const QUERY:&str="SELECT id,user_id,COALESCE(canvas_id,'') canvas_id,revision,COALESCE(execution_epoch,0) execution_epoch,
    COALESCE(execution_owner,'') execution_owner,CAST(lease_expires_at AS TEXT) lease_expires_at,status,state_json state,
    COALESCE(approved_proposal_version,0) approved_proposal_version,COALESCE(approved_proposal_hash,'') approved_proposal_hash,
    COALESCE(approved_operations_json,'') operations, COALESCE(approved_canvas_json,'') baseline,
    CAST(approved_at AS TEXT) approved_at, CAST(created_at AS TEXT) created_at, CAST(updated_at AS TEXT) updated_at
    FROM creation_runs WHERE user_id=?";

#[derive(Debug, Serialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub(super) struct Run {
    pub id: String,
    pub user_id: String,
    pub canvas_id: String,
    pub revision: i64,
    pub execution_epoch: i64,
    pub execution_owner: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lease_expires_at: Option<String>,
    pub status: String,
    pub state: Json<Value>,
    pub approved_proposal_version: i64,
    pub approved_proposal_hash: String,
    #[serde(skip)]
    pub operations: String,
    #[serde(skip)]
    pub baseline: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approved_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Create {
    client_key: String,
    #[serde(default)]
    canvas_id: String,
    #[serde(default)]
    state: Option<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Guard {
    execution_epoch: i64,
    owner: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Claim {
    expected_epoch: i64,
    owner: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Save {
    #[serde(flatten)]
    guard: Guard,
    revision: i64,
    status: String,
    state: Value,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Proposal {
    #[serde(flatten)]
    guard: Guard,
    revision: i64,
    proposal_version: i64,
    proposal: Value,
    ops: Vec<Value>,
}
#[derive(Deserialize)]
pub struct Revoke {
    #[serde(flatten)]
    guard: Guard,
    revision: i64,
}

pub enum Change {
    Claim(Claim),
    Heartbeat(Guard),
    Release(Guard),
    Save(Save),
    Approve(Proposal),
    Revoke(Revoke),
    Canvas(Guard),
}

pub(super) async fn load(db: &mut SqliteConnection, user: &str, id: &str) -> Result<Run> {
    sqlx::query_as(&format!("{QUERY} AND id=?"))
        .bind(user)
        .bind(id)
        .fetch_optional(db)
        .await?
        .ok_or_else(missing)
}

impl Run {
    fn live(&self) -> bool {
        self.lease_expires_at
            .as_deref()
            .and_then(|stamp| chrono::DateTime::parse_from_rfc3339(stamp).ok())
            .is_some_and(|time| time > Utc::now())
    }
    pub fn guard(&self, guard: &Guard) -> Result<()> {
        if guard.owner.is_empty()
            || guard.execution_epoch != self.execution_epoch
            || guard.owner != self.execution_owner
            || !self.live()
        {
            return Err(conflict("执行控制权已过期，请在当前页面重新接管"));
        }
        Ok(())
    }
    pub fn available(&self) -> Result<()> {
        if matches!(self.status.as_str(), "paused" | "completed" | "cancelled") {
            return Err(conflict("请先恢复创作任务"));
        }
        Ok(())
    }
    fn check_version(&self, revision: i64) -> Result<()> {
        if revision == self.revision {
            Ok(())
        } else {
            Err(DbError::RevisionConflict {
                expected: revision,
                actual: self.revision,
            })
        }
    }
    pub fn approved(&self) -> bool {
        self.approved_at.is_some() && !self.approved_proposal_hash.is_empty()
    }
    pub fn ops(&self) -> Result<Vec<Value>> {
        if !self.approved() {
            return Err(conflict("请先确认创作方案"));
        }
        serde_json::from_str(&self.operations).map_err(|_| conflict("方案内容无效，请重新确认"))
    }
}

fn validate_state(state: &Value) -> Result<()> {
    if !state.is_object() {
        return Err(invalid("创作状态必须是对象"));
    }
    validate_json(state)
}
pub async fn create(pool: &SqlitePool, user: &str, req: Create) -> Result<Value> {
    let key = req.client_key.trim();
    if key.is_empty() || key.len() > 120 || user.is_empty() {
        return Err(invalid("缺少稳定会话键或工作区"));
    }
    let state = req.state.unwrap_or_else(|| json!({}));
    validate_state(&state)?;
    let fingerprint = hash(&json!([req.canvas_id, state]));
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let prior: Option<(String, String)> =
        sqlx::query_as("SELECT id,create_hash FROM creation_runs WHERE user_id=? AND client_key=?")
            .bind(user)
            .bind(key)
            .fetch_optional(&mut *tx)
            .await?;
    let id = if let Some((id, existing)) = prior {
        if existing != fingerprint {
            return Err(conflict("同一会话键的内容不同"));
        }
        id
    } else {
        if !req.canvas_id.is_empty()
            && repo_canvas::read_in(&mut tx, user, &req.canvas_id)
                .await?
                .is_none()
        {
            return Err(missing());
        }
        let id = uid();
        sqlx::query("INSERT INTO creation_runs(id,user_id,client_key,create_hash,canvas_id,revision,execution_epoch,execution_owner,
            status,state_json,approved_proposal_version,approved_proposal_hash,approved_operations_json,approved_canvas_json,created_at,updated_at)
            VALUES(?1,?2,?3,?4,?5,1,0,'','idle',?6,0,'','','',?7,?7)")
            .bind(&id).bind(user).bind(key).bind(fingerprint).bind(req.canvas_id).bind(state.to_string())
            .bind(Utc::now().to_rfc3339()).execute(&mut *tx).await?;
        id
    };
    let detail = detail_in(&mut tx, user, &id).await?;
    tx.commit().await?;
    Ok(detail)
}
pub async fn list(pool: &SqlitePool, user: &str) -> Result<Value> {
    let runs = sqlx::query_as::<_, Run>(&format!("{QUERY} ORDER BY updated_at DESC,id"))
        .bind(user)
        .fetch_all(pool)
        .await?;
    Ok(json!({"runs":runs}))
}
async fn detail_in(db: &mut SqliteConnection, user: &str, id: &str) -> Result<Value> {
    let run = load(db, user, id).await?;
    let items = submissions::list_in(db, user, id).await?;
    Ok(json!({"run":run,"submissions":items}))
}
pub async fn get(pool: &SqlitePool, user: &str, id: &str) -> Result<Value> {
    let mut tx = pool.begin().await?;
    let view = detail_in(&mut tx, user, id).await?;
    tx.commit().await?;
    Ok(view)
}
fn expiry() -> String {
    (Utc::now() + Duration::seconds(45)).to_rfc3339()
}
async fn revoke(db: &mut SqliteConnection, run: &Run, stamp: &str) -> Result<()> {
    sqlx::query(
        "UPDATE creation_submissions SET revoked_at=?1,updated_at=?1 WHERE user_id=?2 AND run_id=?3
        AND revoked_at IS NULL AND COALESCE(task_id,'')=''",
    )
    .bind(stamp)
    .bind(&run.user_id)
    .bind(&run.id)
    .execute(db)
    .await?;
    Ok(())
}

pub async fn change(pool: &SqlitePool, user: &str, id: &str, action: Change) -> Result<Value> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let mut run = load(&mut tx, user, id).await?;
    let now = Utc::now().to_rfc3339();
    let mut explicit = None;
    let mut canvas = false;
    match action {
        Change::Claim(req) => {
            if req.owner.trim().is_empty()
                || req.owner.len() > 120
                || req.expected_epoch != run.execution_epoch
            {
                return Err(conflict("执行代次已变化或接管标识无效"));
            }
            if run.live() && run.execution_owner != req.owner {
                return Err(conflict("创作由另一页面执行，请等待释放后再接管"));
            }
            run.execution_epoch += 1;
            run.execution_owner = req.owner;
            run.lease_expires_at = Some(expiry());
        }
        Change::Heartbeat(guard) => {
            run.guard(&guard)?;
            run.lease_expires_at = Some(expiry());
            explicit = Some(json!({"leaseExpiresAt":run.lease_expires_at}));
        }
        Change::Release(guard) => {
            run.guard(&guard)?;
            run.lease_expires_at = None;
            explicit = Some(json!({"released":true}));
        }
        Change::Save(req) => {
            run.guard(&req.guard)?;
            run.check_version(req.revision)?;
            validate_state(&req.state)?;
            if !matches!(
                req.status.as_str(),
                "idle"
                    | "running"
                    | "waiting_answer"
                    | "waiting_proposal"
                    | "waiting_canvas"
                    | "waiting_execution"
                    | "waiting_task"
                    | "paused"
                    | "completed"
                    | "cancelled"
            ) {
                return Err(invalid("创作状态无效"));
            }
            if run.status == "cancelled" && req.status != "cancelled" {
                return Err(conflict("已取消的创作不能继续执行"));
            }
            run.status = req.status;
            run.state = Json(req.state);
        }
        Change::Approve(req) => {
            run.guard(&req.guard)?;
            run.available()?;
            run.check_version(req.revision)?;
            validate_json(&req.proposal)?;
            let fingerprint = hash(&json!([req.proposal, req.ops]));
            if req.proposal_version <= run.approved_proposal_version {
                if req.proposal_version == run.approved_proposal_version
                    && run.approved()
                    && fingerprint == run.approved_proposal_hash
                {
                    return Ok(json!(run));
                }
                return Err(conflict("方案版本已使用，请刷新后确认新版本"));
            }
            run.baseline = canvas_ops::baseline(&mut tx, &run, &req.ops).await?;
            revoke(&mut tx, &run, &now).await?;
            run.approved_at = Some(now.clone());
            run.approved_proposal_hash = fingerprint;
            run.approved_proposal_version = req.proposal_version;
            run.operations = json!(req.ops).to_string();
        }
        Change::Revoke(req) => {
            run.guard(&req.guard)?;
            run.check_version(req.revision)?;
            revoke(&mut tx, &run, &now).await?;
            run.approved_at = None;
            run.approved_proposal_hash.clear();
            run.operations.clear();
            run.baseline.clear();
        }
        Change::Canvas(guard) => {
            run.guard(&guard)?;
            run.available()?;
            if !run.approved() {
                return Err(conflict("请先确认方案"));
            }
            if !run.canvas_id.is_empty() {
                repo_canvas::read_in(&mut tx, user, &run.canvas_id)
                    .await?
                    .ok_or_else(missing)?;
                return Ok(json!({"run":run,"canvasId":run.canvas_id}));
            }
            run.canvas_id = canvas_ops::create(&mut tx, user, &now).await?;
            run.status = "waiting_canvas".into();
            canvas = true;
        }
    }
    let old = run.revision;
    if explicit.is_none() {
        run.revision += 1;
    }
    run.updated_at = now;
    let updated=sqlx::query("UPDATE creation_runs SET revision=?,canvas_id=?,status=?,state_json=?,execution_epoch=?,execution_owner=?,lease_expires_at=?,
        approved_at=?,approved_proposal_version=?,approved_proposal_hash=?,approved_operations_json=?,approved_canvas_json=?,updated_at=?
        WHERE user_id=? AND id=? AND revision=?")
        .bind(run.revision).bind(&run.canvas_id).bind(&run.status).bind(&run.state).bind(run.execution_epoch)
        .bind(&run.execution_owner).bind(&run.lease_expires_at).bind(&run.approved_at).bind(run.approved_proposal_version)
        .bind(&run.approved_proposal_hash).bind(&run.operations).bind(&run.baseline).bind(&run.updated_at)
        .bind(user).bind(id).bind(old).execute(&mut *tx).await?;
    if updated.rows_affected() != 1 {
        return Err(conflict("创作状态已变化"));
    }
    tx.commit().await?;
    if canvas {
        return Ok(json!({"run":run,"canvasId":run.canvas_id}));
    }
    Ok(explicit.unwrap_or_else(|| json!(run)))
}
