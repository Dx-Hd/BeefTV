//! A Go ledger is evidence, not a migration target for Rust. Inspect the
//! physical layout before opening a writer or creating any compatibility tables.
use crate::{CURRENT_SCHEMA_VERSION, DbConfig, DbError};
use serde::Serialize;
use sqlx::{Connection, SqliteConnection, SqlitePool, sqlite::SqliteConnectOptions};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    time::Duration,
};
mod go_v59;
mod import;
pub(crate) use import::register;
pub use import::{HoldCount, hold_count};

pub(crate) const NATIVE_TASK: &str = "NOT EXISTS(
    SELECT 1 FROM rs_legacy_holds h WHERE h.kind='task'
    AND h.owner_id=tasks.user_id AND h.identity=tasks.id)";
pub(crate) const NATIVE_WORKFLOW: &str = "NOT EXISTS(
    SELECT 1 FROM rs_legacy_holds h WHERE h.kind='workflow'
    AND h.owner_id=canvas_workflow_runs.user_id AND h.identity=canvas_workflow_runs.id)";

const RUST_SCHEMA: i64 = 1;

#[derive(Debug, Serialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Empty,
    Rust,
    GoLegacy,
    GoCurrent,
    Future,
    Incomplete,
    Ambiguous,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MigrationReport {
    pub kind: Kind,
    pub current: i64,
    pub expected: i64,
    pub ready: bool,
    pub rust_version: i64,
    pub action: &'static str,
    pub issues: Vec<String>,
    pub holds: HoldCount,
}

impl MigrationReport {
    /// 可供 Rust 提供服务与能否作为 Go 库重新打开是两个判据。
    pub fn runtime_ready(&self) -> bool {
        self.rust_version == RUST_SCHEMA
            && matches!(self.kind, Kind::Rust | Kind::GoCurrent)
            && self.issues.is_empty()
    }

    fn new(kind: Kind, current: i64, rust_version: i64, issues: Vec<String>) -> Self {
        let action = match kind {
            Kind::Empty => "initialize",
            Kind::Rust => "open_rust",
            Kind::GoCurrent => "open_compatible",
            Kind::GoLegacy => "migrate_copy",
            Kind::Future => "use_newer_version",
            Kind::Incomplete | Kind::Ambiguous => "restore_or_review",
        };
        Self {
            kind,
            current,
            expected: CURRENT_SCHEMA_VERSION,
            ready: kind == Kind::GoCurrent,
            action,
            rust_version,
            issues,
            holds: Default::default(),
        }
    }

    pub(crate) fn require_supported(&self) -> Result<(), DbError> {
        let reason = match self.kind {
            Kind::Empty | Kind::Rust | Kind::GoCurrent => return Ok(()),
            Kind::GoLegacy => {
                "旧版 Go 工作区需要先停服并完整冷备，使用受信任的 beeftv-schema-migrate --source <冷备数据库> --output <新副本数据库>，验证后从副本启动"
            }
            Kind::Future => "数据库来自更高版本，拒绝降级写入，请使用兼容版本或恢复完整冷备",
            Kind::Incomplete => "工作区数据库结构不完整，请先在副本核验并从完整备份恢复",
            Kind::Ambiguous => "数据库来源不明或存在冲突的迁移记录，未自动修改，请核对原工作区备份",
        };
        Err(DbError::Conflict(format!(
            "{reason}（Go v{}，Rust v{}）",
            self.current, self.rust_version
        )))
    }
}

/// An absent database is reported as empty. Neither a file nor an application
/// directory is created. Honor an outstanding WAL rather than silently losing it.
pub async fn inspect(config: &DbConfig) -> Result<MigrationReport, DbError> {
    let options = config.options()?;
    let file = options.get_filename();
    if file == Path::new(":memory:")
        || config.dsn.as_deref().is_some_and(|dsn| {
            let (name, params) = dsn.split_once('?').unwrap_or((dsn, ""));
            matches!(name, "sqlite::memory:" | "sqlite://:memory:")
                || params.split('&').any(|part| part == "mode=memory")
        })
    {
        return Ok(MigrationReport::new(Kind::Empty, 0, 0, vec![]));
    }
    match std::fs::metadata(file) {
        Ok(meta) if !meta.is_file() => return Err(DbError::Invalid("数据库路径必须是普通文件".into())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if has_sidecar(file, "-wal") || has_sidecar(file, "-journal") {
                return Err(DbError::Conflict("检测到未配对的数据库日志，拒绝创建空库".into()));
            }
            return Ok(MigrationReport::new(Kind::Empty, 0, 0, vec![]));
        }
        Err(e) => return Err(e.into()),
        _ => {}
    }
    let immutable = !has_sidecar(file, "-wal") && !has_sidecar(file, "-journal");
    let readonly = SqliteConnectOptions::new()
        .filename(file)
        .read_only(true)
        .immutable(immutable)
        .pragma("query_only", "ON")
        .busy_timeout(Duration::from_secs(5));
    let mut db = SqliteConnection::connect_with(&readonly).await?;
    let report = classify(&mut db).await?;
    db.close().await?;
    Ok(report)
}

fn has_sidecar(file: &Path, ext: &str) -> bool {
    let mut path = file.as_os_str().to_owned();
    path.push(ext);
    std::fs::metadata(path).is_ok_and(|m| m.len() > 0)
}

#[derive(Default)]
struct Layout {
    columns: BTreeSet<String>,
    pk: BTreeMap<i64, String>,
}

impl Layout {
    fn matches(&self, columns: &str, pk: &str) -> bool {
        columns.split_ascii_whitespace().all(|c| self.columns.contains(c))
            && self
                .pk
                .values()
                .map(String::as_str)
                .eq(pk.split_ascii_whitespace())
    }
}

type Tables = BTreeMap<String, Layout>;

async fn tables(db: &mut SqliteConnection) -> Result<Tables, DbError> {
    let rows: Vec<(String, String, i64)> = sqlx::query_as(
        "SELECT t.name,c.name,c.pk FROM sqlite_schema t JOIN pragma_table_info(t.name) c
         WHERE t.type='table' AND t.name NOT LIKE 'sqlite_%'",
    )
    .fetch_all(db)
    .await?;
    let mut tables = Tables::new();
    for (table, name, ordinal) in rows {
        let layout = tables.entry(table).or_default();
        if ordinal > 0 {
            layout.pk.insert(ordinal, name.clone());
        }
        layout.columns.insert(name);
    }
    Ok(tables)
}

async fn check_go(db: &mut SqliteConnection, tables: &Tables) -> Result<Vec<String>, DbError> {
    let mut issues = Vec::new();
    for &(table, cols, key) in go_v59::TABLES {
        if !tables.get(table).is_some_and(|layout| layout.matches(cols, key)) {
            issues.push(format!("table:{table}"));
        }
    }
    let names: Vec<_> = go_v59::INDEXES.iter().map(|e| e.0).collect();
    type Index = (String, String, bool, bool, String, String);
    let indexes: Vec<Index> = sqlx::query_as(
        "SELECT s.name,s.tbl_name,i.[unique],i.partial,
         (SELECT group_concat(coalesce(name,''),' ') FROM (SELECT name FROM pragma_index_info(s.name) ORDER BY seqno)),
         coalesce(s.sql,'')
         FROM sqlite_schema s JOIN pragma_index_list(s.tbl_name) i ON s.name=i.name
         WHERE s.type='index' AND s.name IN (SELECT value FROM json_each(?))"
    ).bind(serde_json::json!(names).to_string()).fetch_all(db).await?;
    for &(name, table, unique, cols) in go_v59::INDEXES {
        let ok = indexes.iter().any(|(key, t, u, partial, c, ddl)| {
            if name != key || table != t || unique != *u || cols != c {
                return false;
            }
            if name == "idx_creation_conversations_user_import" {
                let statement = ddl
                    .to_ascii_lowercase()
                    .replace(['\n', '\t', '\r', ' ', '\u{60}', '"'], "");
                return *partial
                    && statement
                        .ends_with("whereimport_operation_idisnotnullandimport_operation_id!=''");
            }
            !partial
        });
        if !ok {
            issues.push(format!("index:{name}"));
        }
    }
    Ok(issues)
}

pub(crate) async fn classify(db: &mut SqliteConnection) -> Result<MigrationReport, DbError> {
    let tbl = tables(db).await?;
    let has = |name: &str| tbl.contains_key(name);
    if tbl.is_empty() {
        return Ok(MigrationReport::new(Kind::Empty, 0, 0, vec![]));
    }
    let invalid = |v, r, s: &str| MigrationReport::new(Kind::Incomplete, v, r, vec![s.into()]);
    let mut current = 0i64;
    if let Some(ledger) = tbl.get("local_schema_migrations") {
        if !ledger.matches("version name applied_at", "version") {
            return Ok(invalid(0, 0, "go_ledger"));
        }
        let (latest, bad): (i64, bool) = sqlx::query_as(
            "SELECT coalesce(max(version),0),coalesce(max(version<=0 OR typeof(version)<>'integer'
                OR trim(coalesce(name,''))='' OR trim(coalesce(applied_at,''))=''),0)
             FROM local_schema_migrations",
        )
        .fetch_one(&mut *db)
        .await?;
        current = latest;
        if current > CURRENT_SCHEMA_VERSION {
            return Ok(MigrationReport::new(Kind::Future, current, 0, vec![]));
        }
        if bad {
            return Ok(invalid(current, 0, "go_ledger"));
        }
    }
    let mut rust = 0;
    if has("rs_legacy_holds") && !has("rs_schema_migrations") {
        return Ok(invalid(current, 0, "rust_ledger"));
    }
    if let Some(ledger) = tbl.get("rs_schema_migrations") {
        if !ledger.matches("version name applied_at source_version", "version") {
            return Ok(invalid(current, 0, "rust_ledger"));
        }
        let row: Option<(i64, String, i64)> = sqlx::query_as(
            "SELECT version,name,source_version FROM rs_schema_migrations ORDER BY version DESC LIMIT 1",
        )
        .fetch_optional(&mut *db)
        .await?;
        let Some((version, name, source)) = row else {
            return Ok(invalid(current, 0, "rust_ledger"));
        };
        if version > RUST_SCHEMA {
            return Ok(MigrationReport::new(Kind::Future, current, version, vec![]));
        }
        if version != RUST_SCHEMA || name != import::NAME || source != current {
            return Ok(MigrationReport::new(
                Kind::Ambiguous,
                current,
                version,
                vec!["ledger_mismatch".into()],
            ));
        }
        rust = version;
        if !tbl.get("rs_legacy_holds").is_some_and(|t| {
            t.matches("kind owner_id identity original_state", "kind owner_id identity")
        }) {
            return Ok(invalid(current, rust, "legacy_holds"));
        }
    }
    let core = ["projects", "canvas_projects", "resources", "tasks"]
        .iter()
        .all(|name| has(name));
    let native = rust != 0 || (has("task_bindings") && has("agent_sessions"));
    let old_go = has("users")
        || has("channel_model_price_tiers")
        || has("image_submissions")
        || has("assistant_turns");
    let kind = if current == CURRENT_SCHEMA_VERSION {
        let issues = check_go(db, &tbl).await?;
        if !issues.is_empty() {
            return Ok(MigrationReport::new(Kind::Incomplete, current, rust, issues));
        }
        Kind::GoCurrent
    } else if native && (current != 0 || old_go) {
        Kind::Ambiguous
    } else if native && core && has("workspaces") {
        if !tbl["tasks"].matches(
            "user_id type status client_operation_id input_json result_json",
            "id",
        ) || !tbl["workspaces"].matches("name created_at updated_at", "id")
            || !tbl["canvas_projects"].matches("user_id payload_json revision", "id")
        {
            return Ok(invalid(current, rust, "rust_core"));
        }
        Kind::Rust
    } else if core && ((current > 0 && has("workspaces")) || (current == 0 && old_go)) {
        Kind::GoLegacy
    } else if current > 0 || has("local_schema_migrations") || native {
        Kind::Incomplete
    } else {
        Kind::Ambiguous
    };
    let mut report = MigrationReport::new(kind, current, rust, vec![]);
    if matches!(kind, Kind::Rust | Kind::GoCurrent)
        && sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM workspaces WHERE trim(coalesce(id,''))='')",
        )
        .fetch_one(&mut *db)
        .await?
    {
        return Ok(invalid(current, rust, "workspace_identity"));
    }
    if rust != 0 {
        report.holds = import::counts(db).await?;
    } else if kind == Kind::GoCurrent {
        report.holds = import::pending(db).await?;
    }
    Ok(report)
}
