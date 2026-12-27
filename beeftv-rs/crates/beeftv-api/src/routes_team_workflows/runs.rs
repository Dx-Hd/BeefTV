use super::*;
use graph::Step;

#[derive(Serialize, Deserialize)]
struct StateData {
    definition: Value,
    steps: Vec<Step>,
    cursor: usize,
    operation: String,
    confirmation: Option<Value>,
    after: Option<String>,
    retry: Option<String>,
    view: Value,
}

struct Workflow {
    row: journal::Run,
    data: StateData,
}

fn changed() -> AppError {
    AppError::conflict("团队画布、步骤或报价已变化，请核对原操作")
        .with_reason(ErrorReason::Custom("team_generation_changed".into()))
}
fn forbidden() -> AppError {
    AppError::forbidden("仅原运行成员可操作此工作流")
}
fn admin(member: &TeamMemberRow) -> bool {
    matches!(member.role.as_str(), "owner" | "admin")
}
fn operation() -> String {
    format!("team-workflow:{}", Uuid::new_v4())
}
fn remove(value: &mut Value, keys: &[&str]) {
    if let Some(obj) = value.as_object_mut() {
        for key in keys {
            obj.remove(*key);
        }
    }
}

impl Workflow {
    fn from_row(row: journal::Run) -> Result<Self, AppError> {
        if row.version < 0 {
            return Err(AppError::conflict(
                "迁入的历史运行只可查询，未重新执行或扣费",
            ));
        }
        let data: StateData = serde_json::from_str(&row.state_json).map_err(AppError::internal)?;
        let view = &data.view;
        if view["teamId"] != row.team_id
            || view["memberId"] != row.member_id
            || view["canvasId"] != row.canvas_id
            || view["id"] != row.id
            || view["status"] != row.status
            || view["templateId"] != row.template_id
            || data.cursor >= data.steps.len()
            || view["canvasNodeId"] != data.steps[data.cursor].slot
            || view["steps"]
                .as_array()
                .is_none_or(|s| s.len() != data.steps.len())
        {
            return Err(changed());
        }
        Ok(Self { row, data })
    }
    async fn load(
        s: &AppState,
        m: &TeamMemberRow,
        id: &str,
        owner: bool,
    ) -> Result<Self, ApiError> {
        let row = journal::run(s.db.pool(), &m.team_id, id).await?;
        if owner && row.member_id != m.id {
            return Err(forbidden().into());
        }
        Ok(Self::from_row(row)?)
    }
    async fn save(
        &mut self,
        s: &AppState,
        doc: Option<&CanvasProjectRow>,
    ) -> Result<bool, ApiError> {
        self.data.view["updatedAt"] = json!(Utc::now().to_rfc3339());
        self.row.status = string(&self.data.view["status"]).to_owned();
        self.row.state_json = serde_json::to_string(&self.data).map_err(AppError::internal)?;
        if journal::save(s.db.pool(), &self.row, doc).await? {
            self.row.version += 1;
            return Ok(true);
        }
        Ok(false)
    }
    async fn persist(
        &mut self,
        s: &AppState,
        doc: Option<&CanvasProjectRow>,
    ) -> Result<(), ApiError> {
        if !self.save(s, doc).await? {
            return Err(changed().into());
        }
        Ok(())
    }
    async fn canvas(&self, s: &AppState) -> Result<CanvasProjectRow, ApiError> {
        Ok(
            repo::get_canvas_project(s.db.pool(), &self.row.team_id, &self.row.canvas_id)
                .await?
                .ok_or_else(changed)?,
        )
    }
    async fn validate_canvas(
        &self,
        s: &AppState,
        canvas: &CanvasProjectRow,
    ) -> Result<Value, ApiError> {
        let mut doc: Value =
            serde_json::from_str(&canvas.payload_json).map_err(AppError::internal)?;
        let frozen = graph::compile(
            &mut doc,
            &self.data.definition,
            &self.row.instance_id,
            &self.row.template_id,
            revision(&self.data.view["templateRevision"])?,
            false,
        )
        .map_err(|_| changed())?;
        if frozen != self.data.steps {
            return Err(changed().into());
        }
        for (index, step) in frozen.iter().enumerate() {
            let delivered = &self.data.view["steps"][index];
            if delivered["status"] == "succeeded" {
                check_resource(
                    s,
                    &self.row.team_id,
                    &doc,
                    step,
                    string(&delivered["taskId"]),
                    string(&delivered["resourceId"]),
                )
                .await?;
            }
        }
        Ok(doc)
    }
    fn pending(&mut self, canvas: &mut CanvasProjectRow, doc: &mut Value) -> Result<(), ApiError> {
        let step = &self.data.steps[self.data.cursor];
        graph::prepare(doc, step, self.data.retry.as_deref())?;
        let view = &mut self.data.view;
        remove(
            view,
            &[
                "referenceNodeIds",
                "referenceResourceIds",
                "referenceNodeId",
                "referenceResourceId",
                "stepOperationId",
                "chargeId",
                "taskId",
                "error",
                "canRetryStep",
            ],
        );
        self.data.confirmation = None;
        self.data.operation = operation();
        let index = self.data.cursor;
        if self.data.steps.len() > 1 {
            view["stepCount"] = json!(self.data.steps.len());
            view["stepIndex"] = json!(index);
        }
        if self.data.steps.len() > 1 || self.data.retry.is_some() {
            view["stepOperationId"] = json!(self.data.operation);
        }
        if !step.parents.is_empty() {
            let mut ids = vec![];
            let mut resources = vec![];
            for &i in &step.parents {
                let resource = identifier(&view["steps"][i]["resourceId"], 128)?;
                ids.push(self.data.steps[i].slot.clone());
                resources.push(resource.to_owned());
            }
            view["referenceNodeId"] = json!(ids[0]);
            view["referenceResourceId"] = json!(resources[0]);
            view["referenceNodeIds"] = json!(ids);
            view["referenceResourceIds"] = json!(resources);
        }
        view["steps"][index] = json!({"nodeId":step.node,"title":step.title,"status":"pending"});
        view["canvasRevision"] = json!(canvas.revision + 1);
        view["canvasNodeId"] = json!(step.slot);
        view["status"] = json!("waiting_confirmation");
        view["points"] = json!(0);
        canvas.payload_json = doc.to_string();
        Ok(())
    }
    fn body(&self) -> Value {
        let v = &self.data.view;
        // 文本输入已冻结成提示词，不允许常规节点处理逻辑把它当作参考素材。
        json!({"scene":"workflow","operationId":self.data.operation,"canvasId":self.row.canvas_id,
            "nodeId":v["canvasNodeId"],"canvasRevision":v["canvasRevision"],
            "referenceNodeIds":v.get("referenceNodeIds").cloned().unwrap_or_else(||json!([]))})
    }
    async fn quote(&self, s: &AppState, h: &HeaderMap) -> Result<Value, ApiError> {
        if self.row.status != "waiting_confirmation" {
            return Err(changed().into());
        }
        let canvas = self.canvas(s).await?;
        let v = &self.data.view;
        if v["canvasRevision"] != canvas.revision {
            return Err(changed().into());
        }
        let doc = self.validate_canvas(s, &canvas).await?;
        let step = &self.data.steps[self.data.cursor];
        if graph::slot(&doc, &step.slot)? != &step.metadata {
            return Err(changed().into());
        }
        let q = team_generation::quote_media(s, h, self.body()).await?;
        let refs = |value: &Value| {
            value["referenceNodeIds"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        };
        if q["canvasRevision"] != canvas.revision
            || q["canvasId"] != self.row.canvas_id
            || q["nodeId"] != step.slot
            || q["pricing"]["kind"] != "image"
            || refs(&q) != refs(v)
            || q["pricing"]["referenceImages"].as_u64().unwrap_or(0) != step.parents.len() as u64
            || !string(&q["maskNodeId"]).is_empty()
        {
            return Err(changed().into());
        }
        Ok(q)
    }
    fn matches_receipt(&self, charge: &Value) -> bool {
        let view = &self.data.view;
        let Some(confirm) = self.data.confirmation.as_ref() else {
            return false;
        };
        charge["teamId"] == self.row.team_id
            && charge["memberId"] == self.row.member_id
            && charge["canvasId"] == self.row.canvas_id
            && charge["nodeId"] == view["canvasNodeId"]
            && charge["kind"] == "image"
            && charge["operationId"] == self.data.operation
            && ["canvasRevision", "configRevision", "rateRevision", "points"]
                .iter()
                .all(|key| charge[*key] == confirm[*key])
            && !string(&charge["id"]).is_empty()
            && !string(&charge["taskId"]).is_empty()
            && (view["taskId"].is_null() || view["taskId"] == charge["taskId"])
            && (view["chargeId"].is_null() || view["chargeId"] == charge["id"])
    }
    async fn apply(&mut self, s: &AppState, receipt: &Value) -> Result<(), ApiError> {
        let charge = &receipt["charge"];
        if !self.matches_receipt(charge) {
            return Err(changed().into());
        }
        let idx = self.data.cursor;
        let mut status = "running";
        let mut resource = None;
        let mut error = "";
        let mut retry = false;
        let phase = string(&receipt["outcome"]["phase"]);
        match (string(&receipt["taskStatus"]), string(&charge["status"])) {
            ("succeeded", "settled") if phase == "ready" => {
                let canvas = self.canvas(s).await?;
                let doc = serde_json::from_str(&canvas.payload_json).map_err(AppError::internal)?;
                let id = string(&receipt["result"]["outputs"][0]["resourceId"]);
                if !id.is_empty()
                    && check_resource(
                        s,
                        &self.row.team_id,
                        &doc,
                        &self.data.steps[idx],
                        string(&charge["taskId"]),
                        id,
                    )
                    .await
                    .is_ok()
                {
                    resource = Some(id);
                    status = if idx + 1 == self.data.steps.len() {
                        "succeeded"
                    } else {
                        "waiting_next"
                    };
                } else {
                    error = "任务已完成，仍需核对原节点交付"
                }
            }
            ("cancelled", "refunded" | "settled") if phase != "retrievable" => status = "cancelled",
            ("failed", "refunded" | "settled") if phase == "failed" => {
                status = "failed";
                retry = matches!(
                    string(&receipt["outcome"]["regenerate"]),
                    "allowed" | "confirm"
                );
                error = string(&receipt["error"]);
                if error.is_empty() {
                    error = "原任务失败，请核对扣费回执";
                }
            }
            _ if phase == "retrievable" => error = "原任务仍需核对或取回，请勿重新生成",
            _ => {}
        }
        let mut view = self.data.view.clone();
        remove(&mut view, &["error", "canRetryStep"]);
        view["chargeId"] = charge["id"].clone();
        view["taskId"] = charge["taskId"].clone();
        view["points"] = charge["points"].clone();
        view["status"] = json!(status);
        let step = &mut view["steps"][idx];
        remove(step, &["error"]);
        step["taskId"] = charge["taskId"].clone();
        step["status"] = json!(if resource.is_some() {
            "succeeded"
        } else {
            status
        });
        if let Some(id) = resource {
            step["resourceId"] = json!(id)
        }
        if !error.is_empty() {
            step["error"] = json!(error);
            view["error"] = json!(error)
        }
        if retry {
            view["canRetryStep"] = json!(true)
        }
        let mut outputs = vec![];
        for id in self.data.definition["outputNodeIds"]
            .as_array()
            .ok_or_else(changed)?
        {
            if let Some(step) = view["steps"].as_array().and_then(|steps| {
                steps
                    .iter()
                    .find(|item| item["nodeId"] == *id && item["status"] == "succeeded")
            }) {
                outputs
                    .push(json!({"nodeId":id,"mediaType":"image","resourceId":step["resourceId"]}));
            }
        }
        view["outputs"] = Value::Array(outputs);
        if view != self.data.view {
            self.data.view = view;
            if !self.save(s, None).await? {
                *self = Self::from_row(
                    journal::run(s.db.pool(), &self.row.team_id, &self.row.id).await?,
                )?;
            }
        }
        Ok(())
    }

    async fn refresh(
        &mut self,
        s: &AppState,
        h: &HeaderMap,
        m: &TeamMemberRow,
    ) -> Result<(), ApiError> {
        if !matches!(self.row.status.as_str(), "checking" | "running")
            || (m.id != self.row.member_id && !admin(m))
        {
            return Ok(());
        }
        let original = if let Some(task_id) = self.data.view["taskId"].as_str() {
            Some(team_generation::task(s, h, task_id, "status").await?)
        } else {
            team_generation::lookup(s, h, &self.data.operation).await?
        };
        if let Some(receipt) = original {
            self.apply(s, &receipt).await?;
        }
        Ok(())
    }
}

async fn check_resource(
    s: &AppState,
    team: &str,
    doc: &Value,
    step: &Step,
    task: &str,
    resource: &str,
) -> Result<(), ApiError> {
    let meta = graph::slot(doc, &step.slot)?;
    if meta["taskId"] != task
        || meta["storageKey"] != format!("resource:{resource}")
        || meta["workflowSlot"] != step.metadata["workflowSlot"]
        || meta["status"] == "loading"
        || meta["resourceReloadAvailable"] == true
        || matches!(string(&meta["taskStatus"]), "running" | "queued" | "failed")
        || repo::get_resource(s.db.pool(), team, resource)
            .await?
            .is_none_or(|row| row.status != "ready" || row.kind != "image")
    {
        return Err(changed().into());
    }
    Ok(())
}

fn view(row: journal::Run) -> Result<Value, AppError> {
    if row.version >= 0 {
        return Ok(Workflow::from_row(row)?.data.view);
    }
    let v: Value = serde_json::from_str(&row.state_json).map_err(|_| changed())?;
    if v["legacyReadOnly"] != true
        || v["teamId"] != row.team_id
        || v["memberId"] != row.member_id
        || v["templateId"] != row.template_id
        || v["canvasId"] != row.canvas_id
        || v["instanceId"] != row.instance_id
        || v["id"] != row.id
        || v["status"] != row.status
    {
        return Err(changed());
    }
    Ok(v)
}
async fn current(
    s: &AppState,
    h: &HeaderMap,
    m: &TeamMemberRow,
    row: journal::Run,
) -> Result<Value, ApiError> {
    if row.version < 0 {
        return Ok(view(row)?);
    }
    let mut wf = Workflow::from_row(row)?;
    wf.refresh(s, h, m).await?;
    Ok(wf.data.view)
}
fn replay(row: journal::Run, hash: &str) -> ApiResult<Value> {
    if row.request_hash != hash {
        return Err(AppError::conflict("相同工作流操作号已有不同输入").into());
    }
    Ok(ok(view(row)?))
}

pub(super) async fn start(
    State(s): State<AppState>,
    h: HeaderMap,
    Path(template): Path<String>,
    Json(req): Json<Value>,
) -> ApiResult<Value> {
    let m = member(&s, &h, true).await?;
    let canvas_id = identifier(&req["canvasId"], 80)?;
    let instance = identifier(&req["instanceId"], 80)?;
    let op = identifier(&req["clientOperationId"], 128)?;
    let source = revision(&req["canvasRevision"])?;
    let version = revision(&req["templateRevision"])?;
    let hash = journal::intent(&template, canvas_id, instance, source, version);
    let pool = s.db.pool();
    if let Some(row) = journal::by_operation(pool, &m.team_id, &m.id, op).await? {
        return replay(row, &hash);
    }
    let wf = repo::get_workflow(pool, &m.team_id, &template)
        .await?
        .ok_or_else(|| AppError::not_found("团队工作流不存在"))?;
    let (name, raw) = if version == wf.revision {
        (wf.name, wf.definition_json)
    } else {
        let old = repo::get_workflow_revision(pool, &m.team_id, &template, version)
            .await?
            .ok_or_else(changed)?;
        (old.name, old.definition_json)
    };
    let definition = serde_json::from_str(&raw).map_err(AppError::internal)?;
    let mut canvas = repo::get_canvas_project(pool, &m.team_id, canvas_id)
        .await?
        .ok_or_else(|| AppError::not_found("团队画布不存在"))?;
    if canvas.revision != source {
        if let Some(row) = journal::by_operation(pool, &m.team_id, &m.id, op).await? {
            return replay(row, &hash);
        }
        return Err(changed().into());
    }
    let mut doc = serde_json::from_str(&canvas.payload_json).map_err(AppError::internal)?;
    let steps = graph::compile(&mut doc, &definition, instance, &template, version, true)?;
    let id = Uuid::new_v4().to_string();
    let pending: Vec<_> = steps
        .iter()
        .map(|step| json!({"nodeId":step.node,"title":step.title,"status":"pending"}))
        .collect();
    let view = json!({"id":id,"teamId":m.team_id,"memberId":m.id,"clientOperationId":op,"canvasId":canvas_id,
        "instanceId":instance,"sourceCanvasRevision":source,"templateId":template,"templateName":name,"templateRevision":version,
        "steps":pending,"outputs":[],"createdAt":Utc::now().to_rfc3339()});
    let row = journal::Run {
        id,
        team_id: m.team_id.clone(),
        member_id: m.id.clone(),
        operation_id: op.to_owned(),
        request_hash: hash.clone(),
        canvas_id: canvas_id.to_owned(),
        instance_id: instance.to_owned(),
        template_id: template,
        status: String::new(),
        version: 0,
        state_json: String::new(),
    };
    let data = StateData {
        definition,
        steps,
        cursor: 0,
        operation: String::new(),
        confirmation: None,
        after: None,
        retry: None,
        view,
    };
    let mut wf = Workflow { row, data };
    wf.pending(&mut canvas, &mut doc)?;
    if !wf.save(&s, Some(&canvas)).await? {
        let previous = journal::by_operation(pool, &m.team_id, &m.id, op)
            .await?
            .ok_or_else(|| AppError::conflict("该工作流已有未完成的运行，请核对原操作"))?;
        return replay(previous, &hash);
    }
    Ok(ok(wf.data.view))
}

pub(super) async fn history(
    State(s): State<AppState>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let m = member(&s, &h, false).await?;
    let mut runs = vec![];
    for row in journal::history(s.db.pool(), &m.team_id, &id).await? {
        runs.push(view(row)?);
    }
    Ok(ok(json!({"runs":runs})))
}

pub(super) async fn find(
    State(s): State<AppState>,
    h: HeaderMap,
    Query(q): Query<Value>,
) -> ApiResult<Value> {
    let m = member(&s, &h, false).await?;
    let row = journal::latest(
        s.db.pool(),
        &m.team_id,
        identifier(&q["canvasId"], 80)?,
        identifier(&q["instanceId"], 80)?,
    )
    .await?;
    let Some(row) = row else {
        return Ok(ok(json!({"run":null})));
    };
    Ok(ok(json!({"run":current(&s,&h,&m,row).await?})))
}

pub(super) async fn read(
    State(s): State<AppState>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let m = member(&s, &h, false).await?;
    let row = journal::run(s.db.pool(), &m.team_id, &id).await?;
    Ok(ok(current(&s, &h, &m, row).await?))
}

pub(super) async fn quote(
    State(s): State<AppState>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let m = member(&s, &h, true).await?;
    let wf = Workflow::load(&s, &m, &id, true).await?;
    Ok(ok(wf.quote(&s, &h).await?))
}

pub(super) async fn confirm(
    State(s): State<AppState>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<Value>,
) -> ApiResult<Value> {
    let m = member(&s, &h, true).await?;
    let mut wf = Workflow::load(&s, &m, &id, true).await?;
    if string(&req["stepOperationId"]) != string(&wf.data.view["stepOperationId"]) {
        return Err(changed().into());
    }
    let mut body = wf.body();
    for key in ["canvasRevision", "configRevision", "rateRevision", "points"] {
        if req[key].as_i64().is_none_or(|v| v < 0) {
            return Err(AppError::bad_request("工作流确认参数不完整").into());
        }
        body[key] = req[key].clone();
    }
    let confirmation_matches = |previous: &Value| {
        ["canvasRevision", "configRevision", "rateRevision", "points"]
            .iter()
            .all(|key| previous[*key] == req[*key])
    };
    if let Some(previous) = &wf.data.confirmation {
        if !confirmation_matches(previous) {
            return Err(changed().into());
        }
    } else {
        let submit = async {
            let quote = wf.quote(&s, &h).await?;
            if body["canvasRevision"] != quote["canvasRevision"]
                || body["configRevision"] != quote["configRevision"]
                || body["rateRevision"] != quote["pricing"]["rateRevision"]
                || body["points"] != quote["pricing"]["points"]
            {
                return Err(ApiError(changed()));
            }
            if let Some(digest) = quote.get("promptFingerprint") {
                body["promptFingerprint"] = digest.clone()
            }
            team_generation::submit_media(&s, &h, body).await?;
            Ok(())
        }
        .await;
        // 受理事务同时写入步骤和扣费回执，并发确认即使在报价时碰到新画布版本也只读回原单。
        let operation = wf.data.operation;
        wf = Workflow::load(&s, &m, &id, true).await?;
        if wf.data.operation != operation
            || !wf
                .data
                .confirmation
                .as_ref()
                .is_some_and(confirmation_matches)
        {
            submit?;
            return Err(changed().into());
        }
    }
    wf.refresh(&s, &h, &m).await?;
    Ok(ok(wf.data.view))
}

async fn advance(
    s: &AppState,
    h: &HeaderMap,
    id: &str,
    prior: &str,
    retry: bool,
) -> ApiResult<Value> {
    let m = member(s, h, true).await?;
    let mut wf = Workflow::load(s, &m, id, true).await?;
    if retry && wf.data.retry.as_deref() == Some(prior)
        || !retry && wf.data.after.as_deref() == Some(prior)
    {
        return Ok(ok(wf.data.view));
    }
    if retry {
        if wf.row.status != "failed"
            || wf.data.view["taskId"] != prior
            || wf.data.view["canRetryStep"] != true
        {
            return Err(changed().into());
        }
        let status = team_generation::task(s, h, prior, "status").await?;
        if !wf.matches_receipt(&status["charge"])
            || status["taskStatus"] != "failed"
            || !matches!(string(&status["charge"]["status"]), "refunded" | "settled")
            || status["outcome"]["phase"] != "failed"
            || !matches!(
                string(&status["outcome"]["regenerate"]),
                "allowed" | "confirm"
            )
        {
            return Err(changed().into());
        }
        wf.data.retry = Some(prior.to_owned());
    } else {
        if wf.row.status != "waiting_next"
            || wf.data.operation != prior
            || wf.data.cursor + 1 >= wf.data.steps.len()
        {
            return Err(changed().into());
        }
        wf.data.after = Some(prior.to_owned());
        wf.data.retry = None;
        wf.data.cursor += 1;
    }
    let mut canvas = wf.canvas(s).await?;
    let mut doc = wf.validate_canvas(s, &canvas).await?;
    wf.pending(&mut canvas, &mut doc)?;
    wf.persist(s, Some(&canvas)).await?;
    Ok(ok(wf.data.view))
}

pub(super) async fn next(
    State(s): State<AppState>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<Value>,
) -> ApiResult<Value> {
    advance(
        &s,
        &h,
        &id,
        identifier(&req["afterStepOperationId"], 128)?,
        false,
    )
    .await
}
pub(super) async fn retry(
    State(s): State<AppState>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<Value>,
) -> ApiResult<Value> {
    advance(&s, &h, &id, identifier(&req["failedTaskId"], 80)?, true).await
}

async fn action(s: &AppState, h: &HeaderMap, id: &str, action: &str) -> ApiResult<Value> {
    let m = member(s, h, true).await?;
    let mut wf = Workflow::load(s, &m, id, false).await?;
    if m.id != wf.row.member_id && !(action == "cancel" && admin(&m)) {
        return Err(forbidden().into());
    }
    wf.refresh(s, h, &m).await?;
    match wf.row.status.as_str() {
        "waiting_confirmation" | "waiting_next" if action == "cancel" => {
            wf.data.view["status"] = json!("cancelled");
            let idx = wf.data.cursor + usize::from(wf.row.status == "waiting_next");
            if let Some(step) = wf.data.view["steps"].get_mut(idx) {
                step["status"] = json!("cancelled")
            }
            wf.persist(s, None).await?;
        }
        "running" => {
            let task = identifier(&wf.data.view["taskId"], 80)?;
            let receipt = team_generation::task(s, h, task, action).await?;
            wf.apply(s, &receipt).await?;
        }
        "cancelled" | "succeeded" | "failed" => {}
        _ => return Err(changed().into()),
    }
    Ok(ok(wf.data.view))
}

pub(super) async fn cancel(
    State(s): State<AppState>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    action(&s, &h, &id, "cancel").await
}

pub(super) async fn recover(
    State(s): State<AppState>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    action(&s, &h, &id, "recover").await
}
