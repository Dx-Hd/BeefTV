//! 安装、稿件上传和云端预览使用同一套整包与逐文件身份校验。
use super::*;
use context::package::{MAX_ARCHIVE, MAX_PACKAGE, valid_path};
use std::collections::BTreeMap;

pub(super) fn data_path(path: &str) -> bool {
    if !valid_path(path) {
        return false;
    }
    let path = path.to_ascii_lowercase();
    let name = path.rsplit('/').next().unwrap_or_default();
    !path.split('/').any(|s| s == "node_modules")
        && !matches!(
            name,
            "credentials.json"
                | "tokens.json"
                | "secrets.json"
                | "auth.json"
                | "id_rsa"
                | "id_ed25519"
        )
        && !name.contains("private_key")
        && !name.ends_with(".pem")
        && !name.ends_with(".key")
}
pub(super) fn hash(value: &Value) -> bool {
    value.as_str().is_some_and(|s| {
        s.len() == 64
            && s.bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    })
}
fn identity(list: &Value) -> Option<BTreeMap<&str, (u64, &str)>> {
    let mut files = BTreeMap::new();
    let mut total = 0u64;
    let items = list.as_array()?;
    if items.len() > context::package::MAX_FILES {
        return None;
    }
    for row in items {
        let path = row["path"].as_str()?;
        let size = row["size"].as_u64()?;
        total = total.checked_add(size)?;
        if !data_path(path)
            || total > MAX_PACKAGE
            || !hash(&row["sha256"])
            || files
                .insert(path, (size, row["sha256"].as_str()?))
                .is_some()
        {
            return None;
        }
    }
    files.contains_key("SKILL.md").then_some(files)
}
pub(super) fn same(left: &Value, right: &Value) -> bool {
    identity(left).is_some_and(|map| Some(map) == identity(right))
}

pub(super) async fn verify(
    raw: Vec<u8>,
    expected: &Value,
    manifest: &Value,
    private_check: bool,
) -> Result<skills::Files> {
    if raw.is_empty()
        || raw.len() > MAX_ARCHIVE as usize
        || expected["archiveSha256"] != digest(&raw)
        || expected
            .get("archiveBytes")
            .is_some_and(|n| n.as_u64() != Some(raw.len() as u64))
    {
        return Err(conflict("技能包已变化，请重新读取版本"));
    }
    let files = crate::routes_skills::market_archive(raw)
        .await
        .map_err(|_| conflict("技能包内容不完整或包含无效路径"))?;
    tokio::task::spawn_blocking(move || {
        if !files.get("SKILL.md").is_some_and(|b| {
            std::str::from_utf8(b).is_ok_and(|s| !s.trim().is_empty() && !s.contains('\0'))
        }) {
            return Err(conflict("技能入口文件无效"));
        }
        if private_check {
            for (path, body) in &files {
                if !data_path(path) || transport::sensitive(&String::from_utf8_lossy(body)) {
                    return Err(err(
                        400,
                        "private_skill_data",
                        "请移除私有配置或密钥后再投稿",
                    ));
                }
            }
        }
        let (entries, hash, _) = context::publication::manifest(&files)?;
        Ok((files, hash, json!(entries)))
    })
    .await
    .map_err(AppError::internal)?
    .and_then(|(files, hash, entries)| {
        if expected["contentHash"] != hash || !same(manifest, &entries) {
            return Err(conflict("技能文件与版本清单不一致"));
        }
        Ok(files)
    })
}

pub(super) async fn raw(s: &AppState, pin: &context::Pin) -> Result<Vec<u8>> {
    let path =
        context::package::archive_path(s.db.data_dir(), &pin.skill_id, &pin.version_id, false)?;
    if !tokio::fs::metadata(&path)
        .await
        .is_ok_and(|m| m.len() <= MAX_ARCHIVE)
    {
        return Err(AppError::bad_request("技能归档超过 100 MiB 或无法读取").into());
    }
    tokio::fs::read(path)
        .await
        .map_err(|_| conflict("本地技能文件无法读取"))
}

pub(super) fn public_release(release: &Value) -> Value {
    let mut out = release.clone();
    if let Some(map) = out.as_object_mut() {
        map.retain(|k, _| {
            matches!(
                k.as_str(),
                "skillId"
                    | "releaseId"
                    | "name"
                    | "description"
                    | "author"
                    | "versionLabel"
                    | "license"
                    | "sourceUrl"
                    | "requirements"
                    | "requirementNotes"
                    | "minClientVersion"
                    | "showcase"
                    | "contentHash"
                    | "archiveSha256"
                    | "archiveBytes"
                    | "files"
                    | "publishedAt"
                    | "review"
                    | "compatibility"
                    | "tags"
                    | "aliases"
                    | "kind"
                    | "verification"
            )
        });
    }
    out
}
