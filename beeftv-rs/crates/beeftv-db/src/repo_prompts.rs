//! 兼容 Go 工作区的模板和个人编辑。任务创建事务锁定生效版本，模型请求不再读取变化中的偏好。
use crate::DbError;
use chrono::Utc;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{FromRow, SqliteConnection, SqlitePool};
use std::sync::LazyLock;
use uuid::Uuid;

type Result<T> = std::result::Result<T, DbError>;
const CATALOG: &str = include_str!("../../../../backend/internal/prompts/runtime_catalog.json");
static SPECS: LazyLock<Vec<Spec>> =
    LazyLock::new(|| serde_json::from_str(CATALOG).expect("有效的内置提示词目录"));
static PLACEHOLDER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{\{([^{}]+)\}\}").unwrap());

#[derive(Deserialize)]
struct Spec {
    definition: Value,
    content: String,
    protected: String,
}

impl Spec {
    fn operation(&self) -> &str {
        self.definition["operation"].as_str().unwrap()
    }
    fn validate(&self, content: &str) -> Result<()> {
        let allowed = self.definition["variables"]
            .as_array()
            .into_iter()
            .flatten();
        let mut unsupported = std::collections::BTreeSet::new();
        for m in PLACEHOLDER.find_iter(content) {
            if !allowed.clone().any(|v| v["placeholder"] == m.as_str()) {
                unsupported.insert(m.as_str());
            }
        }
        if unsupported.is_empty() {
            return Ok(());
        }
        Err(DbError::Invalid(format!(
            "模板包含不支持的变量：{}",
            unsupported
                .into_iter()
                .take(12)
                .collect::<Vec<_>>()
                .join("、")
        )))
    }
    fn render(&self, body: &str, vars: &Value) -> Result<String> {
        self.validate(body)?;
        // 对变量只替换一遍，避免正文里恰好出现的 {{变量}} 被二次解释。
        let render = |template: &str| {
            PLACEHOLDER
                .replace_all(template, |m: &regex::Captures<'_>| {
                    let name = &m[1];
                    if name == "受保护输出契约" {
                        self.definition["outputContract"]
                            .as_str()
                            .unwrap_or("")
                            .to_owned()
                    } else {
                        vars[name].as_str().unwrap_or("").trim().to_owned()
                    }
                })
                .into_owned()
        };
        let content = render(body);
        let guard = render(&self.protected);
        Ok([content.trim(), guard.trim()]
            .into_iter()
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n"))
    }
}

fn spec(op: &str) -> Result<&'static Spec> {
    SPECS
        .iter()
        .find(|v| v.operation() == op)
        .ok_or_else(|| DbError::Invalid("不支持的提示词模板类型".into()))
}

pub async fn ensure_schema(pool: &SqlitePool) -> Result<()> {
    let mut db = pool.begin_with("BEGIN IMMEDIATE").await?;
    for q in [
        "CREATE TABLE IF NOT EXISTS prompt_templates(id TEXT PRIMARY KEY,operation TEXT NOT NULL,name TEXT,version INTEGER NOT NULL,
          content TEXT NOT NULL,output_type TEXT NOT NULL,enabled INTEGER NOT NULL,created_by TEXT,created_at TEXT,updated_at TEXT)",
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_prompt_template_operation_version ON prompt_templates(operation,version)",
        "CREATE TABLE IF NOT EXISTS user_prompt_customizations(id TEXT PRIMARY KEY,user_id TEXT NOT NULL,operation TEXT NOT NULL,
         mode TEXT NOT NULL,content TEXT NOT NULL,base_template_id TEXT NOT NULL,created_at TEXT,updated_at TEXT)",
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_user_prompt_operation ON user_prompt_customizations(user_id,operation)",
        "CREATE TABLE IF NOT EXISTS rs_hidden_prompt_templates(user_id TEXT NOT NULL,operation TEXT NOT NULL,PRIMARY KEY(user_id,operation))",
    ]{sqlx::query(q).execute(&mut *db).await?;}
    let now = Utc::now().to_rfc3339();
    for s in SPECS.iter() {
        let d = &s.definition;
        s.validate(&s.content)?;
        sqlx::query("INSERT INTO prompt_templates (id,operation,name,version,content,output_type,enabled,created_by,created_at,updated_at)
           SELECT ?1,?2,?3,1,?4,?5,1,'',?6,?6 WHERE NOT EXISTS(SELECT 1 FROM prompt_templates WHERE operation=?2)")
          .bind(Uuid::new_v4().to_string()).bind(s.operation()).bind(format!("默认{}模板",d["label"].as_str().unwrap()))
          .bind(&s.content).bind(d["outputType"].as_str()).bind(&now).execute(&mut *db).await?;
    }
    db.commit().await?;
    Ok(())
}

#[derive(FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
struct Template {
    id: String,
    operation: String,
    name: String,
    version: i64,
    content: String,
    output_type: String,
    enabled: bool,
    created_at: String,
    updated_at: String,
}
#[derive(FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
struct Edit {
    id: String,
    operation: String,
    mode: String,
    content: String,
    base_template_id: String,
    updated_at: String,
}

async fn active(db: &mut SqliteConnection, op: &str) -> Result<Option<Template>> {
    Ok(sqlx::query_as("SELECT id,operation,COALESCE(name,'') name,version,content,output_type,enabled,
      COALESCE(CAST(created_at AS TEXT),'') created_at,COALESCE(CAST(updated_at AS TEXT),'') updated_at
      FROM prompt_templates WHERE operation=? AND enabled=1 ORDER BY version DESC LIMIT 1").bind(op).fetch_optional(db).await?)
}
async fn edit(db: &mut SqliteConnection, user: &str, op: &str) -> Result<Option<Edit>> {
    Ok(sqlx::query_as("SELECT id,operation,mode,COALESCE(content,'') content,COALESCE(base_template_id,'') base_template_id,
        COALESCE(CAST(updated_at AS TEXT),'') updated_at FROM user_prompt_customizations WHERE user_id=? AND operation=?")
        .bind(user).bind(op).fetch_optional(db).await?)
}

pub async fn list(pool: &SqlitePool, user: &str) -> Result<Value> {
    let mut db = pool.begin().await?;
    let hidden: Vec<String> =
        sqlx::query_scalar("SELECT operation FROM rs_hidden_prompt_templates WHERE user_id=?")
            .bind(user)
            .fetch_all(&mut *db)
            .await?;
    let mut preferences = Vec::new();
    for s in SPECS.iter() {
        let op = s.operation();
        let template = active(&mut db, op).await?;
        let pref = edit(&mut db, user, op).await?;
        let outdated = template
            .as_ref()
            .zip(pref.as_ref())
            .is_some_and(|(t, c)| c.mode == "rewrite" && t.id != c.base_template_id);
        let mut row = json!({"definition":s.definition,"template":template,"outdated":outdated,"hidden":hidden.iter().any(|v|v==op)});
        if let Some(c) = pref {
            row["customization"] = json!(c);
        }
        preferences.push(row);
    }
    db.commit().await?;
    Ok(json!({"preferences":preferences}))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Update {
    mode: Option<String>,
    content: Option<String>,
    hidden: Option<bool>,
    base_template_id: Option<String>,
}

pub async fn save(pool: &SqlitePool, user: &str, op: &str, input: Update) -> Result<Value> {
    let s = spec(op)?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    if let Some(mode) = input.mode.as_deref().map(str::trim) {
        let body = if mode == "inherit" {
            ""
        } else {
            input.content.as_deref().unwrap_or("").trim()
        };
        if !matches!(mode, "inherit" | "append" | "rewrite")
            || (mode != "inherit" && body.is_empty())
        {
            return Err(DbError::Invalid(
                "请指定有效的定制方式并填写个人要求".into(),
            ));
        }
        if body.chars().count() > 12000 {
            return Err(DbError::Invalid("个人提示词最多 12000 个字符".into()));
        }
        s.validate(body)?;
        let t = active(&mut tx, op)
            .await?
            .ok_or_else(|| DbError::Conflict("当前模板没有启用版本".into()))?;
        if input
            .base_template_id
            .as_ref()
            .is_some_and(|expected| *expected != t.id)
        {
            return Err(DbError::Conflict("平台模板已更新，请刷新后重新核对".into()));
        }
        sqlx::query("INSERT INTO user_prompt_customizations(id,user_id,operation,mode,content,base_template_id,created_at,updated_at)
           VALUES(?1,?2,?3,?4,?5,?6,?7,?7) ON CONFLICT(user_id,operation) DO UPDATE SET mode=excluded.mode,
           content=excluded.content,base_template_id=excluded.base_template_id,updated_at=excluded.updated_at")
          .bind(Uuid::new_v4().to_string()).bind(user).bind(op).bind(mode).bind(body).bind(t.id)
          .bind(Utc::now().to_rfc3339()).execute(&mut *tx).await?;
    } else if input.hidden.is_none() || input.content.is_some() || input.base_template_id.is_some()
    {
        return Err(DbError::Invalid("未指定提示词偏好".into()));
    }
    if let Some(h) = input.hidden {
        visibility(&mut tx, user, op, h).await?;
    }
    let stored = edit(&mut tx, user, op).await?;
    tx.commit().await?;
    Ok(json!({"customization":stored,"hidden":input.hidden}))
}

async fn visibility(db: &mut SqliteConnection, user: &str, op: &str, hidden: bool) -> Result<()> {
    let q = if hidden {
        "INSERT INTO rs_hidden_prompt_templates(user_id,operation) VALUES(?,?) ON CONFLICT DO NOTHING"
    } else {
        "DELETE FROM rs_hidden_prompt_templates WHERE user_id=? AND operation=?"
    };
    sqlx::query(q).bind(user).bind(op).execute(db).await?;
    Ok(())
}

pub async fn reset(pool: &SqlitePool, user: &str, op: &str) -> Result<()> {
    spec(op)?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    sqlx::query("DELETE FROM user_prompt_customizations WHERE user_id=? AND operation=?")
        .bind(user)
        .bind(op)
        .execute(&mut *tx)
        .await?;
    visibility(&mut tx, user, op, false).await?;
    tx.commit().await?;
    Ok(())
}

pub(crate) async fn compile(
    db: &mut SqliteConnection,
    user: &str,
    op: &str,
    vars: &Value,
) -> Result<String> {
    let s = spec(op)?;
    let mut content = active(db, op)
        .await?
        .map(|t| t.content)
        .unwrap_or_else(|| s.content.clone());
    if let Some(c) = edit(db, user, op).await? {
        match c.mode.as_str() {
            "append" => content.push_str(&format!("\n\n【用户个性化创作要求】\n{}", c.content)),
            "rewrite" => content = c.content,
            "inherit" => (),
            _ => return Err(DbError::Invalid("个人模板模式无效".into())),
        }
    }
    s.render(&content, vars)
}
