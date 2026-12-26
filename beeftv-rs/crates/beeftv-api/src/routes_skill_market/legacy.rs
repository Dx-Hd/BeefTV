//! Go 使用 skill-market/<workspace hash>/ 下的私有文件。仅导入当前身份的普通文件，绝不修改原件。
use super::*;
use beeftv_core::crypto;
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

fn directory(root: &Path, user: &str, plans: bool) -> Result<Option<PathBuf>> {
    let mut dir = root.canonicalize().map_err(AppError::internal)?;
    let hash = digest(user);
    for part in ["skill-market", hash.as_str(), "plans"] {
        if !plans && part == "plans" {
            break;
        }
        dir.push(part);
        match fs::symlink_metadata(&dir) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Ok(info) if info.file_type().is_dir() && dir.canonicalize().is_ok_and(|p| p == dir) => {
            }
            _ => return Err(conflict("旧版技能市场目录权限或路径异常")),
        }
    }
    Ok(Some(dir))
}

fn read(file: &Path, limit: u64) -> Result<Option<Vec<u8>>> {
    if !file.try_exists().map_err(AppError::internal)? {
        return Ok(None);
    }
    crypto::verify_private_file(file)
        .map_err(|_| conflict("旧版市场记录权限异常，请检查工作区文件"))?;
    let mut bytes = Vec::new();
    fs::File::open(file)
        .map_err(AppError::internal)?
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(AppError::internal)?;
    if bytes.len() as u64 > limit {
        return Err(invalid());
    }
    Ok(Some(bytes))
}
pub(super) fn authorization(s: &AppState) -> Result<Option<Vec<u8>>> {
    let Some(dir) = directory(s.db.data_dir(), &s.workspace_id, false)? else {
        return Ok(None);
    };
    read(&dir.join("authorization.json"), 1 << 20)
}
pub(super) async fn archive(s: &AppState, id: &str) -> Result<Option<Vec<u8>>> {
    if !valid_id(id) {
        return Err(invalid());
    }
    let Some(dir) = directory(s.db.data_dir(), &s.workspace_id, true)? else {
        return Ok(None);
    };
    let file = dir.join(format!("{id}.zip"));
    tokio::task::spawn_blocking(move || read(&file, context::package::MAX_ARCHIVE))
        .await
        .map_err(AppError::internal)?
}

pub(super) async fn plans(s: &AppState) -> Result<()> {
    let Some(dir) = directory(s.db.data_dir(), &s.workspace_id, true)? else {
        return Ok(());
    };
    let imported = db::imported(&s.db, &s.workspace_id).await?;
    let plans = tokio::task::spawn_blocking(move || -> Result<Vec<Value>> {
        let mut out = Vec::new();
        for item in fs::read_dir(dir).map_err(AppError::internal)? {
            let path = item.map_err(AppError::internal)?.path();
            if path.extension().is_none_or(|e| e != "json") {
                continue;
            }
            let Some(id) = path
                .file_stem()
                .and_then(|f| f.to_str())
                .filter(|v| valid_id(v))
            else {
                continue;
            };
            if imported.contains(id) {
                continue;
            }
            let Some(bytes) = read(&path, 1 << 20)? else {
                continue;
            };
            if !beeftv_providers::client::validate_json_keys(&bytes) {
                return Err(invalid());
            }
            let mut plan: Value = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
            if plan["planId"] != id
                || !plan["skillId"].as_str().is_some_and(valid_id)
                || !plan["versionId"].as_str().is_some_and(valid_id)
                || !package::hash(&plan["archiveSha256"])
                || !package::hash(&plan["contentHash"])
                || !plan["metadata"].is_object()
                || !plan["files"].is_array()
                || !plan["createdAt"].is_string()
                || plan["submissionId"]
                    .as_str()
                    .is_some_and(|v| !v.is_empty() && !valid_id(v))
            {
                return Err(invalid());
            }
            if let Some(source) = plan.get_mut("source") {
                *source = package::public_release(source)
            }
            if transport::sensitive(&plan.to_string()) {
                return Err(err(400, "private_skill_data", "请检查旧版投稿中的私有配置"));
            }
            out.push(plan)
        }
        Ok(out)
    })
    .await
    .map_err(AppError::internal)??;
    for plan in plans {
        match db::insert(&s.db, &s.workspace_id, &plan, None).await {
            Ok(()) | Err(DbError::NotFound(_)) => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}
