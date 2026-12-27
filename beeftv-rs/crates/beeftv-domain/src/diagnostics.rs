//! 脱敏诊断包生成器（对应原 `backend/internal/diagnostics`）。
//!
//! 严格脱敏：仅输出计数、开关状态、版本与脱敏元信息，绝不包含 API 密钥或密文。

mod bundle;
pub use bundle::{Bundle, ExportRequest, SCHEMA_VERSION, collect};
mod environment;
mod files;
mod probes;
mod redaction;
pub use environment::{Runtime, environment};
pub use probes::{MediaProbe, StorageProbe, probe_media, probe_storage};

use beeftv_core::AppError;
use beeftv_db::{Database, migration::MigrationReport, repo_diagnostics};
use beeftv_providers::plugin_runtime::PluginRegistry;
use chrono::Utc;
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticsReport {
    pub generated_at: String,
    pub runtime: &'static str,
    pub workspace_id: String,
    pub schema: MigrationReport,
    pub ffmpeg_available: bool,
    pub ffprobe_available: bool,
    pub protocol_plugins: Vec<String>,
    pub provider_count: usize,
    pub active_task_count: usize,
    pub project_count: usize,
    pub canvas_count: usize,
    pub resource_count: usize,
}

pub async fn build_diagnostics_report(
    db: &Database,
    user_id: &str,
    plugins: &PluginRegistry,
) -> Result<DiagnosticsReport, AppError> {
    let (schema, totals, media) = tokio::join!(
        db.migration_report(),
        repo_diagnostics::totals(db.pool(), user_id),
        probe_media()
    );
    let schema = schema.map_err(AppError::internal)?;
    let totals = totals.map_err(AppError::internal)?;
    let mask = redaction::Mask::new();
    let builtins = PluginRegistry::with_builtins().list_manifests();

    Ok(DiagnosticsReport {
        generated_at: Utc::now().to_rfc3339(),
        runtime: "rust",
        workspace_id: mask.id(user_id),
        schema,
        ffmpeg_available: media.ffmpeg,
        ffprobe_available: media.ffprobe,
        protocol_plugins: plugins
            .list_manifests()
            .into_iter()
            .map(|m| {
                if builtins.iter().any(|b| b.id == m.id) {
                    m.id
                } else {
                    mask.id(&m.id)
                }
            })
            .collect(),
        provider_count: totals.providers as usize,
        active_task_count: totals.active as usize,
        project_count: totals.projects as usize,
        canvas_count: totals.canvases as usize,
        resource_count: totals.resources as usize,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow::WorkflowService;
    use crate::{ArtCritiqueService, SkillService, TeamService};
    use beeftv_db::repo::{self, UpsertSkillInput};

    #[tokio::test]
    async fn domain_services_and_diagnostics_roundtrip() {
        let db = Database::open_in_memory().await.unwrap();
        db.ensure_core_tables().await.unwrap();
        let ws = repo::ensure_default_workspace(db.pool()).await.unwrap();

        let wf = WorkflowService::create(&db, &ws.id, "分镜自动流水线".into(), "端到端".into())
            .await
            .unwrap();
        let ver = WorkflowService::publish_version(
            &db,
            &ws.id,
            &wf.id,
            r#"{"steps":[{"type":"text","prompt":"第一集大纲","provider":"mock"}]}"#.into(),
            Some("v1".into()),
        )
        .await
        .unwrap();
        assert_eq!(ver.revision, 1);

        let run = WorkflowService::trigger_run(&db, None, &ws.id, &wf.id, "{}".into())
            .await
            .unwrap();
        assert_eq!(run.status, "dispatched");

        let skill = SkillService::install_or_update(
            &db,
            &ws.id,
            UpsertSkillInput {
                name: "storyboard-pro".into(),
                author_name: "local".into(),
                version_label: "1.0.0".into(),
                source_type: "local".into(),
                description: "强化镜头语言".into(),
                instruction: "# Storyboard".into(),
                status: 1,
            },
        )
        .await
        .unwrap();
        assert_eq!(skill.name, "storyboard-pro");

        let actor = beeftv_db::repo_team_ledger::Principal::local(&ws.id);
        let team = TeamService::create(&db, &actor, "越界制作组".into(), 100)
            .await
            .unwrap();
        let (updated_team, entry) = TeamService::adjust_credits(
            &db,
            &ws.id,
            &team.id,
            beeftv_db::repo::TeamCreditChange {
                operation_id: "diagnostic-render",
                actor: &actor,
                delta: -30,
                note: "渲染扣费",
                expected_balance: Some(100),
            },
        )
        .await
        .unwrap();
        assert_eq!(updated_team.credit_balance, 70);
        assert_eq!(entry.amount, -30);

        let critique = ArtCritiqueService::create(
            &db,
            &ws.id,
            "canvas_node".into(),
            "node-1".into(),
            88,
            "光影氛围极佳，构图略偏左".into(),
            r#"["微调主体重心"]"#.into(),
        )
        .await
        .unwrap();
        assert_eq!(critique.score, 88);

        let report = build_diagnostics_report(&db, &ws.id, &PluginRegistry::with_builtins())
            .await
            .unwrap();
        assert_eq!(report.runtime, "rust");
        assert!(
            report
                .protocol_plugins
                .contains(&"openai-images".to_string())
        );
    }
}
