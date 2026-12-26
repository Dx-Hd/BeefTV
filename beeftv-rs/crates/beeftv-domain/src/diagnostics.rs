//! 脱敏诊断包生成器（对应原 `backend/internal/diagnostics`）。
//!
//! 严格脱敏：仅输出计数、开关状态、版本与脱敏元信息，绝不包含 API 密钥或密文。

use beeftv_core::AppError;
use beeftv_db::{repo, Database, migration::MigrationReport};
use beeftv_media::ffmpeg;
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
    let schema = db.migration_report().await.map_err(AppError::internal)?;
    let providers = repo::list_provider_settings(db.pool(), user_id)
        .await
        .map_err(AppError::internal)?;
    let active_tasks = repo::list_tasks(db.pool(), user_id, None, true, 500)
        .await
        .map_err(AppError::internal)?;
    let projects = repo::list_projects(db.pool(), user_id, 500)
        .await
        .map_err(AppError::internal)?;
    let canvases = repo::list_canvas_projects(db.pool(), user_id, 500)
        .await
        .map_err(AppError::internal)?;
    let resources = repo::list_resources(db.pool(), user_id, None, 500)
        .await
        .map_err(AppError::internal)?;

    Ok(DiagnosticsReport {
        generated_at: Utc::now().to_rfc3339(),
        runtime: "rust",
        workspace_id: user_id.to_string(),
        schema,
        ffmpeg_available: ffmpeg::resolve_ffmpeg().is_ok(),
        ffprobe_available: ffmpeg::resolve_ffprobe().is_ok(),
        protocol_plugins: plugins
            .list_manifests()
            .into_iter()
            .map(|m| m.id)
            .collect(),
        provider_count: providers.len(),
        active_task_count: active_tasks.len(),
        project_count: projects.len(),
        canvas_count: canvases.len(),
        resource_count: resources.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow::WorkflowService;
    use crate::{ArtCritiqueService, SkillService, TeamService};
    use beeftv_db::repo::UpsertSkillInput;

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

        let team = TeamService::create(&db, &ws.id, "越界制作组".into(), 100)
            .await
            .unwrap();
        let (updated_team, entry) =
            TeamService::adjust_credits(&db, &ws.id, &team.id, beeftv_db::repo::TeamCreditChange {
                operation_id: "diagnostic-render",
                actor_id: &ws.id,
                delta: -30,
                note: "渲染扣费",
                expected_balance: Some(100),
            })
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

        let report =
            build_diagnostics_report(&db, &ws.id, &PluginRegistry::with_builtins())
                .await
                .unwrap();
        assert_eq!(report.runtime, "rust");
        assert!(report.protocol_plugins.contains(&"openai-images".to_string()));
    }
}
