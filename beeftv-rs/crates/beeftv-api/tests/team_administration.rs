mod support;

use axum::{
    Router,
    http::{Method, StatusCode},
};
use serde_json::{Value, json};
use support::{account_app, create_team, register, request, team_app};
use uuid::Uuid;

const PERMISSIONS: &str = "/api/team/account/system-permissions";
const GROUPS: &str = "/api/team/groups";
const INVITES: &str = "/api/team/invitations";
const ME: &str = "/api/team/me";
const ACCOUNT: &str = "/api/team/account/me";

async fn ok(app: &Router, method: Method, path: &str, token: &str, body: Value) -> Value {
    let (status, reply) =
        request(app, method, path, token, (!body.is_null()).then_some(body)).await;
    assert_eq!(status, StatusCode::OK, "{path}: {reply}");
    assert_eq!(reply["code"], 0);
    reply["data"].clone()
}

async fn get(app: &Router, path: &str, token: &str) -> Value {
    ok(app, Method::GET, path, token, Value::Null).await
}

async fn denied(
    app: &Router,
    method: Method,
    path: &str,
    token: &str,
    body: Value,
    expected: StatusCode,
) {
    let (status, reply) =
        request(app, method, path, token, (!body.is_null()).then_some(body)).await;
    assert_eq!(status, expected, "{path}: {reply}");
    assert_ne!(reply["code"], 0);
}

fn field(value: &Value, name: &str) -> String {
    value[name]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap()
        .to_owned()
}

async fn join(app: &Router, member: &str, account: &str, role: &str) -> Value {
    let invitation = ok(
        app,
        Method::POST,
        INVITES,
        member,
        json!({"role":role,"hours":24}),
    )
    .await;
    ok(
        app,
        Method::POST,
        "/api/team/account/join",
        account,
        json!({"invitation":invitation["code"]}),
    )
    .await
}

#[tokio::test]
async fn transfer_switches_authority_without_transferring_personal_documents() {
    let (app, first) = account_app().await;
    let second = register(&app, "second-admin").await;
    let first_id = field(&get(&app, ACCOUNT, &first).await["user"], "id");
    let second_id = field(&get(&app, ACCOUNT, &second).await["user"], "id");
    let path = format!("{PERMISSIONS}/{second_id}");
    for (token, title) in [(&first, "first-private"), (&second, "second-private")] {
        ok(
            &app,
            Method::POST,
            "/api/canvas/projects",
            token,
            json!({"id":"private","title":title}),
        )
        .await;
    }
    denied(
        &app,
        Method::PATCH,
        &path,
        &second,
        json!({"transferSuperAdmin":true}),
        StatusCode::FORBIDDEN,
    )
    .await;
    denied(
        &app,
        Method::PATCH,
        &path,
        &first,
        json!({"active":false,"transferSuperAdmin":true}),
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert_eq!(get(&app, ACCOUNT, &second).await["user"]["active"], true);
    let transferred = ok(
        &app,
        Method::PATCH,
        &path,
        &first,
        json!({"transferSuperAdmin":true}),
    )
    .await;
    assert_eq!(transferred["user"]["isSuperAdmin"], true);
    assert_eq!(
        get(&app, PERMISSIONS, &second).await["superAdminUserId"],
        second_id
    );
    denied(
        &app,
        Method::GET,
        PERMISSIONS,
        &first,
        Value::Null,
        StatusCode::FORBIDDEN,
    )
    .await;
    denied(
        &app,
        Method::PATCH,
        &path,
        &second,
        json!({"active":false}),
        StatusCode::BAD_REQUEST,
    )
    .await;
    for (token, title) in [(&first, "first-private"), (&second, "second-private")] {
        assert_eq!(
            get(&app, "/api/canvas/projects/private", token).await["title"],
            title
        );
    }
    let old_path = format!("{PERMISSIONS}/{first_id}");
    let changed = ok(
        &app,
        Method::PUT,
        &old_path,
        &second,
        json!({"permissions":["storage","storage"]}),
    )
    .await;
    assert_eq!(changed["user"]["permissions"], json!(["storage"]));
    denied(
        &app,
        Method::PUT,
        &old_path,
        &second,
        json!({"permissions":["unrecognized"]}),
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert_eq!(
        get(&app, ACCOUNT, &first).await["user"]["permissions"],
        json!(["storage"])
    );
}

#[tokio::test]
async fn password_reset_revokes_all_account_and_member_sessions_without_altering_membership() {
    let (app, admin) = account_app().await;
    let old_pwd = Uuid::new_v4().to_string();
    let new_pwd = Uuid::new_v4().to_string();
    let login_path = "/api/team/account/login";
    let credentials = json!({"login":"second-user","password":old_pwd,"displayName":"Editor"});
    let user = ok(
        &app,
        Method::POST,
        "/api/team/register",
        "",
        credentials.clone(),
    )
    .await;
    let token = field(&user, "session");
    let other_login = field(
        &ok(&app, Method::POST, login_path, "", credentials.clone()).await,
        "session",
    );
    let one = create_team(&app, &token, "组 A").await;
    let two = create_team(&app, &token, "组 B").await;
    let team_id = field(&get(&app, ME, &one).await, "teamId");
    let path = format!("{PERMISSIONS}/{}", field(&user["user"], "id"));
    denied(
        &app,
        Method::PATCH,
        &path,
        &admin,
        json!({"newPassword":"short"}),
        StatusCode::BAD_REQUEST,
    )
    .await;
    get(&app, ME, &two).await;
    ok(
        &app,
        Method::PATCH,
        &path,
        &admin,
        json!({"newPassword":new_pwd}),
    )
    .await;
    for (route, session) in [
        (ACCOUNT, &token),
        (ACCOUNT, &other_login),
        (ME, &one),
        (ME, &two),
    ] {
        denied(
            &app,
            Method::GET,
            route,
            session,
            Value::Null,
            StatusCode::UNAUTHORIZED,
        )
        .await;
    }
    denied(
        &app,
        Method::POST,
        login_path,
        "",
        credentials,
        StatusCode::UNAUTHORIZED,
    )
    .await;
    let fresh = ok(
        &app,
        Method::POST,
        login_path,
        "",
        json!({"login":"second-user","password":new_pwd}),
    )
    .await;
    let fresh_account = field(&fresh, "session");
    let entered = ok(
        &app,
        Method::POST,
        "/api/team/account/enter",
        &fresh_account,
        json!({"teamId":team_id}),
    )
    .await;
    let fresh_team = field(&entered, "session");
    assert_eq!(get(&app, ME, &fresh_team).await["teamId"], team_id);
    ok(&app, Method::PATCH, &path, &admin, json!({"active":false})).await;
    ok(&app, Method::PATCH, &path, &admin, json!({"active":true})).await;
    denied(
        &app,
        Method::GET,
        ACCOUNT,
        &fresh_account,
        Value::Null,
        StatusCode::UNAUTHORIZED,
    )
    .await;
    denied(
        &app,
        Method::GET,
        ME,
        &fresh_team,
        Value::Null,
        StatusCode::UNAUTHORIZED,
    )
    .await;
}

#[tokio::test]
async fn login_verified_before_password_reset_cannot_issue_a_new_session_afterward() {
    use beeftv_db::{Database, repo, repo_team_admin};
    let db = Database::open_in_memory().await.unwrap();
    db.ensure_core_tables().await.unwrap();
    let account = repo::register_team_user_with_session(
        db.pool(),
        "owner".into(),
        "owner".into(),
        "prior-hash".into(),
        "session-hash".into(),
    )
    .await
    .unwrap();
    let workspace = repo::ensure_default_workspace(db.pool()).await.unwrap();
    let team = repo::create_team_with_owner_and_invite(
        db.pool(),
        &workspace.id,
        "studio".into(),
        0,
        &account.id,
        &account.login,
        &account.display_name,
        None,
        None,
    )
    .await
    .unwrap();
    let member = repo::find_team_member_by_user(db.pool(), &team.id, &account.id)
        .await
        .unwrap()
        .unwrap();
    repo_team_admin::manage_user(
        db.pool(),
        &account.id,
        &account.id,
        None,
        Some("new-hash"),
        false,
    )
    .await
    .unwrap();
    for scope in [None, Some(member.id.as_str())] {
        assert!(
            !repo_team_admin::issue_session(db.pool(), &account, scope, "late-session")
                .await
                .unwrap()
        );
    }
}

#[tokio::test]
async fn invitation_access_and_member_changes_follow_live_team_roles() {
    let (app, owner) = team_app().await;
    let user = register(&app, "team-reader").await;
    let member = join(&app, &owner, &user, "viewer").await;
    let viewer = field(&member, "session");
    let id = field(&member["member"], "id");
    let update = format!("/api/team/members/{id}");
    let team_id = field(&member["member"], "teamId");
    let owner_id = field(&get(&app, ME, &owner).await, "id");
    denied(
        &app,
        Method::GET,
        INVITES,
        &viewer,
        Value::Null,
        StatusCode::FORBIDDEN,
    )
    .await;
    denied(
        &app,
        Method::POST,
        INVITES,
        &viewer,
        json!({"role":"editor","hours":24}),
        StatusCode::FORBIDDEN,
    )
    .await;
    denied(
        &app,
        Method::POST,
        INVITES,
        &owner,
        json!({"role":"admin","hours":721}),
        StatusCode::BAD_REQUEST,
    )
    .await;
    denied(
        &app,
        Method::PATCH,
        &update,
        &owner,
        json!({"role":"owner"}),
        StatusCode::BAD_REQUEST,
    )
    .await;
    denied(
        &app,
        Method::PATCH,
        &format!("/api/team/members/{owner_id}"),
        &owner,
        json!({"active":false}),
        StatusCode::FORBIDDEN,
    )
    .await;
    ok(
        &app,
        Method::PATCH,
        &update,
        &owner,
        json!({"role":"admin"}),
    )
    .await;
    assert_eq!(get(&app, ME, &viewer).await["role"], "admin");
    let list = get(&app, INVITES, &viewer).await;
    assert_eq!(list[0]["role"], "viewer");
    assert!(list[0].get("secretHash").is_none());
    let invite = ok(
        &app,
        Method::POST,
        INVITES,
        &viewer,
        json!({"role":"editor","hours":24}),
    )
    .await;
    let revoke = format!("{INVITES}/{}", field(&invite["invitation"], "id"));
    for _ in 0..2 {
        assert_eq!(
            ok(&app, Method::DELETE, &revoke, &owner, Value::Null).await["revoked"],
            true
        );
    }
    ok(
        &app,
        Method::PATCH,
        &update,
        &owner,
        json!({"role":"editor"}),
    )
    .await;
    denied(
        &app,
        Method::GET,
        INVITES,
        &viewer,
        Value::Null,
        StatusCode::FORBIDDEN,
    )
    .await;
    ok(
        &app,
        Method::PATCH,
        &update,
        &owner,
        json!({"active":false}),
    )
    .await;
    denied(
        &app,
        Method::POST,
        "/api/team/account/enter",
        &user,
        json!({"teamId":team_id}),
        StatusCode::FORBIDDEN,
    )
    .await;
    ok(&app, Method::PATCH, &update, &owner, json!({"active":true})).await;
    denied(
        &app,
        Method::GET,
        ME,
        &viewer,
        Value::Null,
        StatusCode::UNAUTHORIZED,
    )
    .await;
    let reopened = ok(
        &app,
        Method::POST,
        "/api/team/account/enter",
        &user,
        json!({"teamId":team_id}),
    )
    .await;
    assert_eq!(reopened["member"]["role"], "editor");
}

#[tokio::test]
async fn groups_share_storage_but_never_link_members_from_another_team() {
    let (app, account) = account_app().await;
    let owner = create_team(&app, &account, "第一组").await;
    let foreign = create_team(&app, &account, "第二组").await;
    let guest = register(&app, "member-b").await;
    let member = join(&app, &owner, &guest, "editor").await;
    let token = field(&member, "session");
    let member_id = field(&member["member"], "id");
    let team_id = field(&member["member"], "teamId");
    let admin = format!("/api/teams/{team_id}");
    let admin_groups = format!("{admin}/groups");
    denied(
        &app,
        Method::POST,
        GROUPS,
        &token,
        json!({"name":"禁止创建"}),
        StatusCode::FORBIDDEN,
    )
    .await;
    denied(
        &app,
        Method::POST,
        GROUPS,
        &owner,
        json!({"name":"   "}),
        StatusCode::BAD_REQUEST,
    )
    .await;
    let group = ok(
        &app,
        Method::POST,
        GROUPS,
        &owner,
        json!({"name":"  原画  "}),
    )
    .await;
    let g = field(&group, "id");
    assert_eq!(group["name"], "原画");
    let link = format!("{GROUPS}/{g}/members/{member_id}");
    for _ in 0..2 {
        ok(&app, Method::PUT, &link, &owner, json!({"present":true})).await;
    }
    let view = get(&app, &admin_groups, &account).await;
    assert_eq!(view["members"], json!([{"groupId":g,"memberId":member_id}]));
    let outsider = field(&get(&app, ME, &foreign).await, "id");
    let foreign_link = format!("{GROUPS}/{g}/members/{outsider}");
    denied(
        &app,
        Method::PUT,
        &foreign_link,
        &owner,
        json!({"present":true}),
        StatusCode::FORBIDDEN,
    )
    .await;
    denied(
        &app,
        Method::PUT,
        &link,
        &foreign,
        json!({"present":true}),
        StatusCode::FORBIDDEN,
    )
    .await;
    ok(
        &app,
        Method::PATCH,
        &format!("{admin_groups}/{g}"),
        &account,
        json!({"name":"分镜"}),
    )
    .await;
    assert_eq!(get(&app, GROUPS, &token).await["groups"][0]["name"], "分镜");
    ok(
        &app,
        Method::PATCH,
        &format!("{admin}/members/{member_id}"),
        &account,
        json!({"role":"viewer"}),
    )
    .await;
    assert_eq!(get(&app, ME, &token).await["role"], "viewer");
    ok(
        &app,
        Method::DELETE,
        &format!("{admin_groups}/{g}"),
        &account,
        Value::Null,
    )
    .await;
    assert_eq!(
        get(&app, GROUPS, &owner).await,
        json!({"groups":[],"members":[]})
    );
}
