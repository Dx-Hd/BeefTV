//! 核心业务领域层（1:1 对齐 Go 物理表与业务语义）。

pub mod diagnostics;
pub mod pricing;
pub mod workflow;

use beeftv_core::AppError;
use beeftv_db::{
    models::{ArtCritiqueRow, SkillRow, TeamMemberRow, TeamPointEventRow, TeamRow},
    repo::{self, UpsertSkillInput},
    Database, DbError,
};

pub struct SkillService;

impl SkillService {
    pub async fn list(db: &Database, owner_id: &str) -> Result<Vec<SkillRow>, AppError> {
        repo::list_skills(db.pool(), owner_id)
            .await
            .map_err(AppError::internal)
    }

    pub async fn install_or_update(
        db: &Database,
        owner_id: &str,
        input: UpsertSkillInput,
    ) -> Result<SkillRow, AppError> {
        if input.name.trim().is_empty() {
            return Err(AppError::bad_request("技能名称不能为空"));
        }
        repo::upsert_skill(db.pool(), owner_id, input)
            .await
            .map_err(AppError::internal)
    }

    pub async fn uninstall(db: &Database, owner_id: &str, id: &str) -> Result<bool, AppError> {
        repo::delete_skill(db.pool(), owner_id, id)
            .await
            .map_err(AppError::internal)
    }
}

pub struct TeamService;

impl TeamService {
    pub async fn list(db: &Database, workspace_id: &str) -> Result<Vec<TeamRow>, AppError> {
        repo::list_teams(db.pool(), workspace_id)
            .await
            .map_err(AppError::internal)
    }

    pub async fn create(
        db: &Database,
        actor: &beeftv_db::repo_team_ledger::Principal,
        name: String,
        initial_credits: i64,
    ) -> Result<TeamRow, AppError> {
        if name.trim().is_empty() {
            return Err(AppError::bad_request("团队名称不能为空"));
        }
        repo::create_team(db.pool(), actor, name.trim().to_string(), initial_credits)
            .await
            .map_err(|e| match e {
                DbError::Forbidden(msg) => AppError::forbidden(msg),
                DbError::Invalid(msg) => AppError::bad_request(msg),
                other => AppError::internal(other),
            })
    }

    pub async fn members(
        db: &Database,
        workspace_id: &str,
        team_id: &str,
    ) -> Result<Vec<TeamMemberRow>, AppError> {
        let _team = repo::get_team(db.pool(), workspace_id, team_id)
            .await
            .map_err(AppError::internal)?
            .ok_or_else(|| AppError::not_found("团队不存在"))?;
        repo::list_team_members(db.pool(), team_id)
            .await
            .map_err(AppError::internal)
    }

    pub async fn add_member(
        db: &Database,
        workspace_id: &str,
        team_id: &str,
        member_name: String,
        role: String,
    ) -> Result<TeamMemberRow, AppError> {
        let _team = repo::get_team(db.pool(), workspace_id, team_id)
            .await
            .map_err(AppError::internal)?
            .ok_or_else(|| AppError::not_found("团队不存在"))?;
        if member_name.trim().is_empty() {
            return Err(AppError::bad_request("成员名称不能为空"));
        }
        let safe_role = match role.trim() {
            "admin" => "admin",
            _ => "member",
        };
        repo::add_team_member(
            db.pool(),
            team_id,
            member_name.trim().to_string(),
            safe_role.to_string(),
        )
        .await
        .map_err(AppError::internal)
    }

    pub async fn adjust_credits(
        db: &Database,
        workspace_id: &str,
        team_id: &str,
        change: repo::TeamCreditChange<'_>,
    ) -> Result<(TeamRow, TeamPointEventRow), AppError> {
        if !change.valid() {
            return Err(AppError::bad_request("积分操作编号、金额、备注或余额无效"));
        }
        match repo::append_team_credit(db.pool(), workspace_id, team_id, change)
            .await
        {
            Ok(Some(res)) => Ok(res),
            Ok(None) => Err(AppError::not_found("团队或积分账户不存在")),
            Err(DbError::Forbidden(msg)) => Err(AppError::forbidden(msg)),
            Err(DbError::NotFound(msg)) => Err(AppError::not_found(msg)),
            Err(DbError::RevisionConflict { .. }) => Err(AppError::conflict("团队余额已变更，请刷新后核对")
                .with_reason(beeftv_core::ErrorReason::Custom("team_point_balance_changed".into()))),
            Err(DbError::Conflict(msg)) => Err(AppError::conflict(msg)
                .with_reason(beeftv_core::ErrorReason::Custom("team_point_grant_changed".into()))),
            Err(e) => Err(AppError::internal(e)),
        }
    }
}

pub struct ArtCritiqueService;

impl ArtCritiqueService {
    pub async fn list(
        db: &Database,
        user_id: &str,
        target_id: Option<&str>,
    ) -> Result<Vec<ArtCritiqueRow>, AppError> {
        repo::list_art_critiques(db.pool(), user_id, target_id)
            .await
            .map_err(AppError::internal)
    }

    pub async fn create(
        db: &Database,
        user_id: &str,
        target_type: String,
        target_id: String,
        score: i64,
        summary: String,
        issues_json: String,
    ) -> Result<ArtCritiqueRow, AppError> {
        if target_id.trim().is_empty() {
            return Err(AppError::bad_request("评审目标 ID 不能为空"));
        }
        repo::create_art_critique(
            db.pool(),
            user_id,
            target_type,
            target_id.trim().to_string(),
            score,
            summary,
            issues_json,
        )
        .await
        .map_err(AppError::internal)
    }
}
