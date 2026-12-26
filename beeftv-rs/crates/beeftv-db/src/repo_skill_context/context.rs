use super::*;
use std::path::Path;

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Context {
    pub canvas_id: String,
    pub session_id: String,
    pub scope_id: String,
    pub revision: i64,
    pub active_pins: Vec<Pin>,
    pub lifecycle: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Change {
    pub session_id: String,
    pub expected_revision: i64,
    pub action: String,
    pub request_id: String,
    #[serde(default)]
    pub pins: Vec<Value>,
}

pub(super) fn stale() -> Error {
    Error::conflict(
        "skill_context_revision_conflict",
        "技能状态已变化，请刷新后重试",
    )
}
fn pending() -> Error {
    Error::conflict("skill_scope_reset_pending", "新任务正在准备，请重试原请求")
}
fn invalid() -> Error {
    Error::bad("invalid_skill_context_request", "技能请求参数无效")
}

pub(super) async fn read(
    c: &mut SqliteConnection,
    user: &str,
    canvas: &str,
    session: &str,
) -> Result<Context> {
    check_session(c, user, canvas, session).await?;
    sqlx::query("INSERT INTO assistant_skill_contexts (user_id,canvas_id,durable_session_id,scope_id,revision,active_pins_json,lifecycle,updated_at)
        VALUES(?,?,?,?,0,'[]','active',?) ON CONFLICT DO NOTHING")
        .bind(user).bind(canvas).bind(session).bind(Uuid::new_v4().simple().to_string()).bind(now()).execute(&mut *c).await?;
    let (scope_id,revision,pins,lifecycle):(String,i64,String,String)=sqlx::query_as(
        "SELECT scope_id,revision,active_pins_json,lifecycle FROM assistant_skill_contexts WHERE user_id=? AND canvas_id=? AND durable_session_id=?")
        .bind(user).bind(canvas).bind(session).fetch_one(c).await?;
    let active_pins = serde_json::from_str(&pins).map_err(|_| Error::stored())?;
    Ok(Context {
        canvas_id: canvas.into(),
        session_id: session.into(),
        scope_id,
        revision,
        active_pins,
        lifecycle,
    })
}

pub async fn current(db: &Database, user: &str, canvas: &str, session: &str) -> Result<Context> {
    let mut tx = db.pool().begin_with("BEGIN IMMEDIATE").await?;
    let context = read(&mut tx, user, canvas, session).await?;
    tx.commit().await?;
    Ok(context)
}

fn parse(values: &[Value]) -> Result<Vec<Pin>> {
    if values.len() > 4 {
        return Err(Error::bad("skill_selection_limit", "每轮最多选择 4 个技能"));
    }
    let mut items = values.iter().map(Pin::parse).collect::<Result<Vec<_>>>()?;
    items.sort_by(|a, b| a.skill_id.cmp(&b.skill_id));
    if items.windows(2).any(|a| a[0].skill_id == a[1].skill_id) {
        return Err(Error::bad(
            "invalid_skill_selection",
            "同一轮不能重复选择同一技能",
        ));
    }
    Ok(items)
}

async fn verify(
    c: &mut SqliteConnection,
    dir: &Path,
    user: &str,
    pins: &mut [Pin],
) -> Result<Vec<package::Package>> {
    let mut packages = Vec::new();
    let mut bytes = 0usize;
    if pins.len() > 4 {
        return Err(invalid());
    }
    for pin in pins {
        let data = package::resolve(c, dir, user, pin, "", false).await?;
        bytes += data.entry.len();
        if bytes > 512 << 10 {
            return Err(Error::bad(
                "skill_instruction_too_large",
                "所选技能正文总量超过 512 KiB，请减少所选技能",
            ));
        }
        *pin = data.pin.clone();
        packages.push(data);
    }
    Ok(packages)
}

pub(super) fn skipped() -> Value {
    json!({"exitCode":-1,"timedOut":false,"cancelled":true,"durationMs":0,"stdout":"","stderr":"用户未批准或技能状态已改变","outputFiles":[]})
}

async fn save(
    c: &mut SqliteConnection,
    user: &str,
    row: &mut Context,
    revoke: bool,
    exempt: &str,
) -> Result<()> {
    let updated=sqlx::query("UPDATE assistant_skill_contexts SET scope_id=?,revision=revision+1,active_pins_json=?,lifecycle=?,updated_at=?
        WHERE user_id=? AND canvas_id=? AND durable_session_id=? AND revision=? AND lifecycle='active'")
        .bind(&row.scope_id).bind(json!(row.active_pins).to_string()).bind(&row.lifecycle).bind(now())
        .bind(user).bind(&row.canvas_id).bind(&row.session_id).bind(row.revision).execute(&mut *c).await?;
    if updated.rows_affected() != 1 {
        return Err(stale());
    }
    row.revision += 1;
    sqlx::query("UPDATE rs_assistant_script_proposals SET status='skipped',result_json=?,updated_at=?,input_sealed=''
        WHERE user_id=? AND status='pending' AND turn_id<>? AND turn_id IN
        (SELECT turn_id FROM rs_assistant_skill_bindings WHERE user_id=? AND canvas_id=? AND session_id=?)")
        .bind(skipped().to_string()).bind(now()).bind(user).bind(exempt).bind(user).bind(&row.canvas_id).bind(&row.session_id).execute(&mut *c).await?;
    if revoke {
        sqlx::query("DELETE FROM rs_assistant_script_permissions WHERE user_id=? AND canvas_id=? AND session_id=?")
            .bind(user).bind(&row.canvas_id).bind(&row.session_id).execute(c).await?;
    }
    Ok(())
}

pub async fn change(db: &Database, user: &str, canvas: &str, request: &Change) -> Result<Context> {
    if request.request_id.trim().is_empty()
        || request.request_id.len() > 160
        || request.expected_revision < 0
    {
        return Err(invalid());
    }
    let mut pins = parse(&request.pins)?;
    let action = request.action.as_str();
    if !matches!(action, "activate" | "clear" | "new_scope" | "refresh")
        || (!pins.is_empty() && matches!(action, "clear" | "refresh"))
    {
        return Err(invalid());
    }
    let hash =
        digest(json!([action, pins.iter().map(Pin::identity).collect::<Vec<_>>()]).to_string());
    let mut tx = db.pool().begin_with("BEGIN IMMEDIATE").await?;
    let session = &request.session_id;
    let mut state = read(&mut tx, user, canvas, session).await?;
    let prior: Option<(String, String)> = sqlx::query_as(
        "SELECT digest,result_json FROM assistant_skill_context_mutations
        WHERE user_id=? AND canvas_id=? AND durable_session_id=? AND request_id=?",
    )
    .bind(user)
    .bind(canvas)
    .bind(session)
    .bind(&request.request_id)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some((old, body)) = prior {
        if old != hash {
            return Err(Error::conflict(
                "skill_context_request_conflict",
                "相同请求标识已用于另一技能操作",
            ));
        }
        return serde_json::from_str(&body).map_err(|_| Error::stored());
    }
    if state.lifecycle != "active" {
        return Err(pending());
    }
    if state.revision != request.expected_revision {
        return Err(stale());
    }
    let busy:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM rs_assistant_turns WHERE user_id=? AND session_id=? AND status IN ('running','finalizing'))")
        .bind(user).bind(session).fetch_one(&mut *tx).await?;
    if busy {
        return Err(Error::conflict(
            "skill_context_busy",
            "本轮助手仍在运行，请结束后再变更技能",
        ));
    }
    if action == "refresh" {
        pins = state.active_pins;
    }
    if action == "new_scope" {
        state.lifecycle = "reset_pending".into();
        state.scope_id = Uuid::new_v4().simple().to_string();
    }
    verify(&mut tx, db.data_dir(), user, &mut pins).await?;
    state.active_pins = pins;
    save(
        &mut tx,
        user,
        &mut state,
        matches!(action, "clear" | "new_scope"),
        "",
    )
    .await?;
    sqlx::query("INSERT INTO assistant_skill_context_mutations(user_id,canvas_id,durable_session_id,request_id,digest,result_json,created_at)
        VALUES(?,?,?,?,?,?,?)")
        .bind(user).bind(canvas).bind(session).bind(&request.request_id).bind(hash).bind(json!(state).to_string()).bind(now())
        .execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(state)
}

pub async fn acknowledge(
    db: &Database,
    user: &str,
    request: &Change,
    mut state: Context,
) -> Result<Context> {
    let mut tx = db.pool().begin_with("BEGIN IMMEDIATE").await?;
    let updated=sqlx::query("UPDATE assistant_skill_contexts SET lifecycle='active',updated_at=? WHERE user_id=? AND canvas_id=?
        AND durable_session_id=? AND scope_id=? AND revision=? AND lifecycle='reset_pending'")
        .bind(now()).bind(user).bind(&state.canvas_id).bind(&state.session_id).bind(&state.scope_id).bind(state.revision)
        .execute(&mut *tx).await?;
    if updated.rows_affected() != 1 {
        return Err(stale());
    }
    state.lifecycle = "active".into();
    sqlx::query("UPDATE assistant_skill_context_mutations SET result_json=? WHERE user_id=? AND canvas_id=? AND durable_session_id=? AND request_id=?")
        .bind(json!(state).to_string()).bind(user).bind(&state.canvas_id).bind(&state.session_id).bind(&request.request_id).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(state)
}

pub async fn bind(
    db: &Database,
    user: &str,
    canvas: &str,
    session: &str,
    turn: &str,
    selection: &[Value],
    supplement: bool,
) -> Result<Vec<package::Package>> {
    let mut tx = db.pool().begin_with("BEGIN IMMEDIATE").await?;
    let valid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM rs_assistant_turns WHERE user_id=? AND canvas_id=? AND session_id=? AND id=? AND status='running')")
        .bind(user).bind(canvas).bind(session).bind(turn).fetch_one(&mut *tx).await?;
    if !valid {
        return Err(Error::missing());
    }
    let mut state = read(&mut tx, user, canvas, session).await?;
    if state.lifecycle != "active" {
        return Err(pending());
    }
    let existing: Option<(String, i64, String)> = sqlx::query_as(
        "SELECT scope_id,revision,pins_json FROM rs_assistant_skill_bindings
        WHERE user_id=? AND turn_id=?",
    )
    .bind(user)
    .bind(turn)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some((scope, revision, body)) = &existing {
        if scope != &state.scope_id
            || *revision != state.revision
            || body != &json!(state.active_pins).to_string()
        {
            return Err(stale());
        }
    } else if supplement {
        return Err(stale());
    }
    let mut pins = if selection.is_empty() || supplement {
        state.active_pins.clone()
    } else {
        parse(selection)?
    };
    if supplement {
        for pin in parse(selection)? {
            if let Some(current) = pins.iter().find(|p| p.skill_id == pin.skill_id) {
                if !pin.same(current) {
                    return Err(stale());
                }
            } else {
                pins.push(pin);
            }
        }
        if pins.len() > 4 {
            return Err(Error::bad("skill_selection_limit", "每轮最多选择 4 个技能"));
        }
        pins.sort_by(|a, b| a.skill_id.cmp(&b.skill_id));
    }
    let packages = verify(&mut tx, db.data_dir(), user, &mut pins).await?;
    if existing.is_some() && !supplement && pins != state.active_pins {
        return Err(stale());
    }
    let encoded = json!(pins).to_string();
    if pins != state.active_pins {
        state.active_pins = pins;
        save(&mut tx, user, &mut state, false, turn).await?;
    }
    sqlx::query("INSERT INTO rs_assistant_skill_bindings(user_id,turn_id,canvas_id,session_id,scope_id,revision,pins_json) VALUES(?,?,?,?,?,?,?)
        ON CONFLICT(user_id,turn_id) DO UPDATE SET revision=excluded.revision,pins_json=excluded.pins_json")
        .bind(user).bind(turn).bind(canvas).bind(session).bind(state.scope_id).bind(state.revision).bind(encoded)
        .execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(packages)
}
