//! A request carries an identity, never a cached entitlement. Every privileged
//! ledger transaction resolves that identity in the same database snapshot.
use super::{LedgerError, Result};
use crate::{DbError, repo_member_sessions::resolve_member_session_in, repo_team::auth_expired};
use sqlx::SqliteConnection;

pub struct Principal {
    workspace: String,
    identity: Identity,
}

enum Identity {
    Local,
    Account {
        id: String,
        session: String,
        team_admin: bool,
    },
    Member {
        id: String,
        session: String,
    },
}

impl Principal {
    /// Only the server's non-hosted, credential-free workspace entry uses this.
    pub fn local(workspace: &str) -> Self {
        Self {
            workspace: workspace.into(),
            identity: Identity::Local,
        }
    }

    pub fn account(workspace: &str, id: &str, session_hash: &str) -> Self {
        Self {
            workspace: workspace.into(),
            identity: Identity::Account {
                id: id.into(),
                session: session_hash.into(),
                team_admin: false,
            },
        }
    }

    /// The legacy team adjustment also requires a current owner/admin role.
    pub fn require_team_admin(mut self) -> Result<Self> {
        let Identity::Account { team_admin, .. } = &mut self.identity else {
            return Err(LedgerError::Forbidden);
        };
        *team_admin = true;
        Ok(self)
    }

    pub fn member(workspace: &str, id: &str, session_hash: &str) -> Self {
        Self {
            workspace: workspace.into(),
            identity: Identity::Member {
                id: id.into(),
                session: session_hash.into(),
            },
        }
    }

    pub fn workspace(&self) -> &str {
        &self.workspace
    }

    pub fn id(&self) -> &str {
        match &self.identity {
            Identity::Local => &self.workspace,
            Identity::Account { id, .. } | Identity::Member { id, .. } => id,
        }
    }

    async fn workspace_team(&self, db: &mut SqliteConnection, team: &str) -> Result<()> {
        if self.workspace.is_empty() || team.is_empty() {
            return Err(LedgerError::Forbidden);
        }
        let found: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM dxtv_teams WHERE workspace_id=? AND id=?)",
        )
        .bind(&self.workspace)
        .bind(team)
        .fetch_one(db)
        .await?;
        if !found {
            return Err(LedgerError::NotFound);
        }
        Ok(())
    }

    pub(super) async fn admin(
        &self,
        db: &mut SqliteConnection,
        team: Option<&str>,
    ) -> Result<&str> {
        if self.workspace.trim().is_empty() || self.id().trim().is_empty() {
            return Err(LedgerError::Forbidden);
        }
        match &self.identity {
            Identity::Local => (),
            Identity::Member { .. } => return Err(LedgerError::Forbidden),
            Identity::Account {
                id,
                session,
                team_admin,
            } => {
                let expires: Option<String> = sqlx::query_scalar(
                    "SELECT CAST(s.expires_at AS TEXT)
                    FROM dxtv_team_user_sessions s JOIN dxtv_team_users u ON u.id=s.user_id
                    WHERE s.user_id=? AND s.secret_hash=? AND u.active=1",
                )
                .bind(id)
                .bind(session)
                .fetch_optional(&mut *db)
                .await?;
                if session.trim().is_empty() || expires.as_deref().is_none_or(auth_expired) {
                    return Err(LedgerError::Forbidden);
                }
                // Reuse the transfer/configuration rules for the current super administrator.
                crate::repo_team_admin::admin_settings(db, id)
                    .await
                    .map_err(|e| match e {
                        DbError::Sqlx(e) => LedgerError::Sql(e),
                        _ => LedgerError::Forbidden,
                    })?;
                if *team_admin {
                    let team = team.ok_or(LedgerError::Forbidden)?;
                    let eligible: bool = sqlx::query_scalar(
                        "SELECT EXISTS(SELECT 1 FROM dxtv_team_members
                        WHERE team_id=? AND user_id=? AND active=1 AND role IN ('owner','admin'))",
                    )
                    .bind(team)
                    .bind(id)
                    .fetch_one(&mut *db)
                    .await?;
                    if !eligible {
                        return Err(LedgerError::Forbidden);
                    }
                }
            }
        }
        if let Some(team) = team {
            self.workspace_team(db, team).await?;
        }
        Ok(self.id())
    }

    pub(crate) async fn check_admin(
        &self,
        db: &mut SqliteConnection,
        workspace: &str,
        team: Option<&str>,
    ) -> std::result::Result<&str, DbError> {
        if workspace != self.workspace {
            return Err(DbError::Forbidden("工作区身份不匹配".into()));
        }
        self.admin(db, team).await.map_err(|e| match e {
            LedgerError::Sql(e) => DbError::Sqlx(e),
            LedgerError::NotFound => DbError::NotFound("团队不存在".into()),
            _ => DbError::Forbidden("当前账号无权管理团队积分".into()),
        })
    }

    /// None denotes a system administrator. A team administrator may read all
    /// member totals but still receives the redacted team account view.
    pub(super) async fn member_scope(
        &self,
        db: &mut SqliteConnection,
        team: &str,
    ) -> Result<Option<(&str, bool)>> {
        let Identity::Member { id, session } = &self.identity else {
            self.admin(db, Some(team)).await?;
            return Ok(None);
        };
        if id.trim().is_empty()
            || session.trim().is_empty()
            || self.workspace.trim().is_empty()
            || team.trim().is_empty()
        {
            return Err(LedgerError::Forbidden);
        }
        let member = resolve_member_session_in(db, &self.workspace, session)
            .await?
            .filter(|m| m.id == *id && m.team_id == team)
            .ok_or(LedgerError::Forbidden)?;
        match member.role.as_str() {
            "admin" | "owner" => Ok(Some((id, true))),
            "editor" | "member" | "viewer" => Ok(Some((id, false))),
            _ => Err(LedgerError::Forbidden),
        }
    }
}
