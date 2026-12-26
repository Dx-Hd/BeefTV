//! 脚本提案只保存固定版本和经批准的参数。执行前重新检查当前轮次、上下文和包中全部文件。
use super::*;
use context::{Context, skipped, stale};

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Request {
    pub canvas_id: String,
    pub skill_id: String,
    pub version_id: String,
    pub content_hash: String,
    pub script_path: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub stdin: String,
    #[serde(default)]
    pub timeout_sec: u64,
    #[serde(default)]
    pub use_workspace_output_dir: bool,
    #[serde(default)]
    pub note: String,
}

pub struct Claim {
    pub proposal: Value,
    pub request_hash: String,
    pub code: Option<String>,
    pub sealed: String,
    pub remember: bool,
    pub fresh: bool,
}

fn public(proposal: Value) -> Claim {
    Claim {
        proposal,
        request_hash: String::new(),
        code: None,
        sealed: String::new(),
        remember: false,
        fresh: false,
    }
}
fn duplicate() -> Error {
    Error::conflict("proposal_already_handled", "脚本提案已处理或正在执行")
}
fn invalid() -> Error {
    Error::bad("invalid_script_args", "技能脚本参数无效")
}

async fn actor(
    c: &mut SqliteConnection,
    user: &str,
    turn: &str,
    canvas: &str,
    status: &str,
) -> Result<Context> {
    let row:Option<(String,String,String,i64,String)>=sqlx::query_as("SELECT b.session_id,t.permission_mode,b.scope_id,b.revision,b.pins_json
        FROM rs_assistant_skill_bindings b JOIN rs_assistant_turns t ON t.id=b.turn_id AND t.user_id=b.user_id
         AND t.session_id=b.session_id AND t.canvas_id=b.canvas_id
        JOIN rs_assistant_context active ON active.user_id=t.user_id AND active.canvas_id=t.canvas_id AND active.session_id=t.session_id AND active.scope_rev=t.scope_rev
        WHERE b.user_id=? AND b.turn_id=? AND b.canvas_id=? AND t.status=? AND t.intent_revoked=0
          AND CASE WHEN json_valid(t.output_json) THEN coalesce(json_extract(t.output_json,'$.undone'),0)=0 ELSE 0 END")
        .bind(user).bind(turn).bind(canvas).bind(status).fetch_optional(&mut *c).await?;
    let (session, permission, scope, revision, pins) = row.ok_or_else(Error::missing)?;
    if !matches!(permission.as_str(), "canvas" | "full-access") {
        return Err(Error::denied("只读助手不能提议或运行技能脚本"));
    }
    let current = context::read(c, user, canvas, &session).await?;
    let bound: Vec<Pin> = serde_json::from_str(&pins).map_err(|_| Error::stored())?;
    if current.revision != revision
        || current.scope_id != scope
        || current.lifecycle != "active"
        || bound != current.active_pins
    {
        return Err(stale());
    }
    Ok(current)
}

fn request_hash(pin: &Pin, path: &str, args: &Value, stdin: &str, timeout: u64) -> String {
    digest(json!([pin.identity(), path, args, stdin, timeout]).to_string())
}

pub fn matches_receipt(proposal: &Value, stdin: &str, expected: &str) -> bool {
    let Ok(pin) = Pin::parse(proposal) else {
        return false;
    };
    let Some(path) = proposal["scriptPath"].as_str() else {
        return false;
    };
    let Some(timeout) = proposal["timeoutSec"].as_u64() else {
        return false;
    };
    package::interpreter(path).is_some_and(|kind| proposal["interpreter"] == kind)
        && request_hash(&pin, path, &proposal["args"], stdin, timeout) == expected
}

async fn verified(
    c: &mut SqliteConnection,
    db: &Database,
    user: &str,
    state: &Context,
    pin: &Pin,
    path: &str,
) -> Result<String> {
    if !state.active_pins.iter().any(|p| p.same(pin)) {
        return Err(Error::denied("本轮没有启用这个技能版本"));
    }
    if package::interpreter(path).is_none() {
        return Err(Error::bad(
            "unsupported_script_interpreter",
            "不支持该技能脚本的路径或解释器",
        ));
    }
    let file = package::resolve(c, db.data_dir(), user, pin, path, false).await?;
    let code = String::from_utf8(file.selected).map_err(|_| invalid())?;
    if code.trim().is_empty() {
        return Err(invalid());
    }
    Ok(code)
}

pub async fn propose(
    db: &Database,
    user: &str,
    turn: &str,
    args: Value,
    sealed: String,
) -> Result<Claim> {
    let req: Request = serde_json::from_value(args).map_err(|_| invalid())?;
    if req.use_workspace_output_dir {
        return Err(Error::denied("云端技能脚本不开放宿主机目录"));
    }
    if req.args.len() > 64
        || req.args.iter().any(|v| v.len() > 4096 || v.contains('\0'))
        || req.args.iter().map(String::len).sum::<usize>() > 65536
        || req.stdin.len() > 65536
        || req.stdin.contains('\0')
        || req.note.len() > 4096
        || req.timeout_sec > 1800
    {
        return Err(invalid());
    }
    let pin = Pin::parse(&json!(req))?;
    let timeout = if req.timeout_sec == 0 {
        5
    } else {
        req.timeout_sec.min(5)
    };
    let hash = request_hash(
        &pin,
        &req.script_path,
        &json!(req.args),
        &req.stdin,
        timeout,
    );
    let kind = package::interpreter(&req.script_path).ok_or_else(invalid)?;
    let mut tx = db.pool().begin_with("BEGIN IMMEDIATE").await?;
    let state = actor(&mut tx, user, turn, &req.canvas_id, "running").await?;
    let prior: Option<(String, String, String)> = sqlx::query_as(
        "SELECT status,proposal_json,result_json FROM rs_assistant_script_proposals
        WHERE user_id=? AND turn_id=? AND request_hash=?",
    )
    .bind(user)
    .bind(turn)
    .bind(&hash)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some((status, body, result)) = prior {
        return Ok(public(public_proposal(&status, &body, &result)?));
    }
    let code = verified(&mut tx, db, user, &state, &pin, &req.script_path).await?;
    let active = state
        .active_pins
        .iter()
        .find(|p| p.same(&pin))
        .ok_or_else(stale)?;
    let auto:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM rs_assistant_script_permissions
        WHERE user_id=? AND canvas_id=? AND session_id=? AND scope_id=? AND digest=?)
        OR EXISTS(SELECT 1 FROM system_settings WHERE key='assistant_settings' AND updated_by=? AND ?='node'
        AND CASE WHEN json_valid(value_json) THEN json_type(value_json,'$.skillScriptAutoRun')='true' ELSE 0 END)")
        .bind(user).bind(&req.canvas_id).bind(&state.session_id).bind(&state.scope_id).bind(&hash)
        .bind(user).bind(kind).fetch_one(&mut *tx).await?;
    let id = format!("sp-{}", &Uuid::new_v4().simple().to_string()[..16]);
    let status = if auto { "running" } else { "pending" };
    let at = now();
    let proposal = json!({"proposalId":id,"turnId":turn,"canvasId":req.canvas_id,"sessionId":state.session_id,
        "skillId":pin.skill_id,"versionId":pin.version_id,"contentHash":pin.content_hash,"skillName":active.skill_name,"version":active.version,
        "scriptPath":req.script_path,"interpreter":kind,"runtime":if kind=="node"{"quickjs"}else{"linux-isolated"},"args":req.args,
        "hasStdin":!req.stdin.is_empty(),"stdinPreview":req.stdin.trim().chars().take(120).collect::<String>(),
        "note":req.note,"timeoutSec":timeout,
        "useWorkspaceOutputDir":false,"status":status,"createdAt":at,"updatedAt":at});
    sqlx::query("INSERT INTO rs_assistant_script_proposals(user_id,proposal_id,turn_id,request_hash,status,proposal_json,input_sealed,created_at,updated_at)
       VALUES(?,?,?,?,?,?,?,?,?)")
        .bind(user).bind(&id).bind(turn).bind(&hash).bind(status).bind(proposal.to_string()).bind(&sealed).bind(&at).bind(&at)
        .execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(Claim {
        proposal,
        code: auto.then_some(code),
        request_hash: hash,
        sealed,
        remember: false,
        fresh: true,
    })
}

pub async fn claim(
    db: &Database,
    user: &str,
    turn: &str,
    id: &str,
    canvas: &str,
    always: bool,
    reject: bool,
) -> Result<Claim> {
    let mut tx = db.pool().begin_with("BEGIN IMMEDIATE").await?;
    expire_in(&mut tx, user, turn).await?;
    let row: Option<(String, String, String, String, String)> = sqlx::query_as(
        "SELECT status,proposal_json,result_json,input_sealed,request_hash
        FROM rs_assistant_script_proposals WHERE user_id=? AND turn_id=? AND proposal_id=?",
    )
    .bind(user)
    .bind(turn)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let (status, body, result, sealed, hash) = row.ok_or_else(Error::missing)?;
    let mut proposal = public_proposal(&status, &body, &result)?;
    if proposal["canvasId"] != canvas || proposal["turnId"] != turn || proposal["proposalId"] != id
    {
        return Err(Error::missing());
    }
    if status != "pending" {
        // 终态只读本人的历史回执，不重新取得运行权，不受后来一轮的授权变更影响。
        let session = proposal["sessionId"].as_str().ok_or_else(Error::missing)?;
        check_session(&mut tx, user, canvas, session).await?;
        if (reject && status == "skipped")
            || (!reject && matches!(status.as_str(), "completed" | "failed" | "cancelled"))
        {
            tx.commit().await?;
            return Ok(public(proposal));
        }
        return Err(duplicate());
    }
    let state = actor(&mut tx, user, turn, canvas, "completed").await?;
    if proposal["sessionId"] != state.session_id {
        return Err(stale());
    }
    let code = if reject {
        None
    } else {
        let path = proposal["scriptPath"].as_str().ok_or_else(invalid)?;
        Some(verified(&mut tx, db, user, &state, &Pin::parse(&proposal)?, path).await?)
    };
    let status = if reject { "skipped" } else { "running" };
    let data = if reject {
        skipped().to_string()
    } else {
        String::new()
    };
    let changed=sqlx::query("UPDATE rs_assistant_script_proposals SET status=?,updated_at=?,result_json=?,input_sealed=''
        WHERE user_id=? AND turn_id=? AND proposal_id=? AND status='pending'")
        .bind(status).bind(now()).bind(&data).bind(user).bind(turn).bind(id).execute(&mut *tx).await?;
    if changed.rows_affected() != 1 {
        return Err(duplicate());
    }
    tx.commit().await?;
    proposal = public_proposal(status, &body, &data)?;
    Ok(Claim {
        proposal,
        code,
        request_hash: hash,
        sealed,
        remember: always && !reject,
        fresh: true,
    })
}

pub async fn finish(
    db: &Database,
    user: &str,
    proposal: &Value,
    result: &Value,
    remember: bool,
) -> Result<Value> {
    let mut tx = db.pool().begin_with("BEGIN IMMEDIATE").await?;
    let status = if result["exitCode"] == 0 {
        "completed"
    } else {
        "failed"
    };
    let id = proposal["proposalId"].as_str().ok_or_else(invalid)?;
    let turn = proposal["turnId"].as_str().ok_or_else(invalid)?;
    let canvas = proposal["canvasId"].as_str().ok_or_else(invalid)?;
    let mut saved = proposal.clone();
    saved["status"] = json!(status);
    saved["updatedAt"] = json!(now());
    let changed=sqlx::query("UPDATE rs_assistant_script_proposals SET status=?,result_json=?,proposal_json=?,updated_at=?,input_sealed=''
         WHERE user_id=? AND turn_id=? AND proposal_id=? AND status='running'")
        .bind(status).bind(result.to_string()).bind(saved.to_string()).bind(now()).bind(user).bind(turn).bind(id)
        .execute(&mut *tx).await?;
    if changed.rows_affected() != 1 {
        return Err(duplicate());
    }
    let grant = if remember && status == "completed" {
        match actor(&mut tx, user, turn, canvas, "completed").await {
            Ok(scope) => Some(scope),
            Err(e) if e.status < 500 => None,
            Err(e) => return Err(e),
        }
    } else {
        None
    };
    if let Some(active) = grant {
        sqlx::query("INSERT INTO rs_assistant_script_permissions(user_id,canvas_id,session_id,scope_id,digest)
            SELECT ?,?,?,?,request_hash FROM rs_assistant_script_proposals WHERE user_id=? AND proposal_id=? AND turn_id=?
            ON CONFLICT DO NOTHING")
            .bind(user).bind(canvas).bind(active.session_id).bind(active.scope_id).bind(user).bind(id).bind(turn)
            .execute(&mut *tx).await?;
    }
    tx.commit().await?;
    saved["result"] = result.clone();
    Ok(saved)
}

// 沙箱排队与执行各至多五秒。中途重启失去结果时，只登记中断，绝不再次执行脚本。
pub(super) async fn expire_in(c: &mut SqliteConnection, user: &str, turn: &str) -> Result<()> {
    const EXPIRED: &str = "user_id=? AND turn_id=? AND status='running' AND julianday(updated_at)<julianday('now','-60 seconds')";
    let expired: bool = sqlx::query_scalar(&format!(
        "SELECT EXISTS(SELECT 1 FROM rs_assistant_script_proposals WHERE {EXPIRED})"
    ))
    .bind(user)
    .bind(turn)
    .fetch_one(&mut *c)
    .await?;
    if !expired {
        return Ok(());
    }
    let mut interrupted = skipped();
    interrupted["stderr"] = json!("技能脚本执行已中断，未自动重试");
    sqlx::query(&format!("UPDATE rs_assistant_script_proposals SET status='cancelled',result_json=?,input_sealed='',updated_at=? WHERE {EXPIRED}"))
        .bind(interrupted.to_string()).bind(now()).bind(user).bind(turn).execute(c).await?;
    Ok(())
}
