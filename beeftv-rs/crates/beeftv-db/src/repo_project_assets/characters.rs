use super::*;
use crate::repo_team_projects::{ProjectError, character as shared};

fn convert(e: ProjectError) -> DbError {
    match e {
        ProjectError::Invalid(message) => invalid(message),
        ProjectError::Conflict(message) => conflict(message),
        ProjectError::NotFound => missing(),
        ProjectError::Sql(e) => DbError::Sqlx(e),
        ProjectError::SourceChanged => conflict("项目内容已变化"),
        ProjectError::Json(_) => conflict("角色版本数据格式无效"),
    }
}

pub async fn voices(pool: &SqlitePool, user: &str) -> Result<Value> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let now = stamp();
    for &name in shared::BUILTIN {
        let label = format!("{}{}", name[..1].to_uppercase(), &name[1..]);
        sqlx::query("INSERT INTO voice_profiles(id,user_id,name,provider,voice_key,language,timbre,sample_resource_id,
            compatible_models_json,status,created_at,updated_at) VALUES(?,?,?,'openai_compatible',?,'多语言','','','[]','active',?,?)
            ON CONFLICT(user_id,provider,voice_key) DO NOTHING")
            .bind(uid()).bind(user).bind(label).bind(name).bind(&now).bind(&now).execute(&mut *tx).await?;
    }
    let mut profiles = shared::voice_list(&mut tx, user).await.map_err(convert)?;
    profiles.retain(|v| {
        !v["id"]
            .as_str()
            .is_some_and(|id| id.starts_with("builtin:"))
    });
    tx.commit().await?;
    Ok(json!({"profiles":profiles}))
}

pub(super) async fn card(
    db: &mut SqliteConnection,
    user: &str,
    project: &str,
    asset: &str,
    version: Option<&str>,
) -> Result<Value> {
    let mut result = shared::read_card(db, user, project, asset, version, true)
        .await
        .map_err(convert)?;
    Ok(result["character"].take())
}

pub async fn character(
    pool: &SqlitePool,
    user: &str,
    project: &str,
    asset: &str,
    version: Option<&str>,
) -> Result<Value> {
    let mut tx = pool.begin().await?;
    let mut summary = summary_in(&mut tx, user, project, asset).await?;
    if summary["category"] != "character" || summary["character"].is_null() {
        return Err(missing());
    }
    if let Some(v) = version.filter(|s| !s.trim().is_empty()) {
        summary["character"] = card(&mut tx, user, project, asset, Some(v.trim())).await?;
    }
    tx.commit().await?;
    Ok(json!({"asset":summary,"character":summary["character"]}))
}

pub(super) async fn write(
    db: &mut SqliteConnection,
    user: &str,
    project: &str,
    asset: &str,
    action: Change,
    body: &Value,
) -> Result<String> {
    if !body.is_object() {
        return Err(invalid("角色数据无效"));
    }
    for key in [
        "name",
        "voiceProfileId",
        "sampleResourceId",
        "voiceName",
        "instructions",
        "versionId",
    ] {
        string(body, key)?;
    }
    let result = shared::write(db, user, project, asset, action, body, true)
        .await
        .map_err(convert)?;
    Ok(string(&result["asset"], "id")?.to_owned())
}

pub async fn edit_character(
    pool: &SqlitePool,
    user: &str,
    project: &str,
    asset: &str,
    action: Change,
    body: Value,
) -> Result<Value> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    context::active(&mut tx, user, project).await?;
    let id = write(&mut tx, user, project, asset, action, &body).await?;
    context::touch(&mut tx, user, project).await?;
    let summary = summary_in(&mut tx, user, project, &id).await?;
    tx.commit().await?;
    Ok(json!({"asset":summary,"character":summary["character"]}))
}
