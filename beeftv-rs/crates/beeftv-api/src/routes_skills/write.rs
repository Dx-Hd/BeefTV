use super::*;
use axum::{
    body::to_bytes,
    extract::{Multipart, Request, multipart::MultipartRejection},
};
use beeftv_db::repo_skills::{Metadata, Source};
use serde::{Deserialize, de::DeserializeOwned};
use std::collections::HashMap;

pub(super) async fn read<T: DeserializeOwned>(request: Request) -> Result<T, AppError> {
    let raw = to_bytes(request.into_body(), 2 << 20)
        .await
        .map_err(|_| AppError::new(413, "技能请求过大"))?;
    serde_json::from_slice(&raw).map_err(|_| AppError::bad_request("技能请求参数无效"))
}

fn valid_url(value: &str) -> bool {
    value.len() <= 8192
        && url::Url::parse(value).is_ok_and(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.host_str().is_some()
                && url.username().is_empty()
                && url.password().is_none()
        })
}
fn tag(value: &str) -> String {
    if skills::CATEGORIES.iter().any(|v| v.0 == value.trim()) {
        value.trim().into()
    } else {
        "others".into()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Mutation {
    skill_name: String,
    description: String,
    #[serde(default)]
    instruction: String,
    #[serde(default)]
    tag: String,
    #[serde(default)]
    is_private: bool,
    #[serde(default)]
    markdown_url: String,
    #[serde(default)]
    showcase_media: Vec<skills::Media>,
    #[serde(default)]
    extra_info: String,
}

impl Mutation {
    fn normalize(self) -> Result<(Metadata, String), AppError> {
        let name = self.skill_name.trim();
        let description = self.description.trim();
        let instruction = self.instruction.trim();
        let markdown_url = self.markdown_url.trim();
        let extra = self.extra_info.trim();
        let mut media = self.showcase_media;
        if !self.tag.trim().is_empty() && tag(&self.tag) != self.tag.trim() {
            return Err(AppError::bad_request("请选择有效的技能分类"));
        }
        if !(1..=80).contains(&name.chars().count())
            || !(1..=1024).contains(&description.chars().count())
            || instruction.chars().count() > 100000
            || extra.chars().count() > 2000
            || media.len() > 8
        {
            return Err(AppError::bad_request(
                "技能名称、简介、指令、补充信息或展示媒体超出允许范围",
            ));
        }
        if !markdown_url.is_empty() && !valid_url(markdown_url) {
            return Err(AppError::bad_request(
                "Markdown 地址必须是有效的 HTTP(S) 链接",
            ));
        }
        for item in &mut media {
            item.kind = item.kind.trim().into();
            item.showcase_url = item.showcase_url.trim().into();
            item.showcase_uri = item.showcase_uri.trim().into();
            if !matches!(item.kind.as_str(), "image" | "video")
                || !valid_url(&item.showcase_url)
                || item.showcase_url.chars().count() > 2000
                || item.showcase_uri.chars().count() > 500
            {
                return Err(AppError::bad_request("展示媒体类型或链接无效"));
            }
        }
        Ok((
            Metadata {
                name: name.into(),
                description: description.into(),
                private: self.is_private,
                tag: tag(&self.tag),
                markdown_url: markdown_url.into(),
                extra: extra.into(),
                media,
            },
            instruction.into(),
        ))
    }
}

pub(super) async fn create(State(s): State<AppState>, req: Request) -> ApiResult<Value> {
    let (meta, entry) = read::<Mutation>(req).await?.normalize()?;
    let info = metadata::parse(entry.as_bytes())?;
    let source = Source {
        kind: "markdown".into(),
        url: meta.markdown_url.clone(),
        ..Default::default()
    };
    let version = if info.version.is_empty() {
        "1"
    } else {
        &info.version
    };
    let files = skills::Files::from([("SKILL.md".into(), entry.into_bytes())]);
    let skill = skills::install(&s.db, &s.workspace_id, meta, source, version, files)
        .await
        .map_err(error)?;
    Ok(ok(json!({"skill":skill})))
}
pub(super) async fn update(
    State(s): State<AppState>,
    Path(id): Path<String>,
    req: Request,
) -> ApiResult<Value> {
    let (meta, entry) = read::<Mutation>(req).await?.normalize()?;
    let markdown = if entry.is_empty() {
        None
    } else {
        let info = metadata::parse(entry.as_bytes())?;
        let version = if info.version.is_empty() {
            chrono::Utc::now().format("%Y%m%d-%H%M%S").to_string()
        } else {
            info.version
        };
        Some((entry, version))
    };
    let skill = skills::edit(&s.db, &s.workspace_id, &id, meta, markdown)
        .await
        .map_err(error)?;
    Ok(ok(json!({"skill":skill})))
}
pub(super) async fn delete(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<Value> {
    skills::delete(&s.db, &s.workspace_id, &id)
        .await
        .map_err(error)?;
    Ok(ok(json!({"deleted":true})))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Rollback {
    skill_id: String,
    version_id: String,
}
pub(super) async fn rollback(State(s): State<AppState>, req: Request) -> ApiResult<Value> {
    let args = read::<Rollback>(req).await?;
    let skill = skills::rollback(&s.db, &s.workspace_id, &args.skill_id, &args.version_id)
        .await
        .map_err(error)?;
    Ok(ok(json!({"skill":skill})))
}

pub(super) fn imported(
    files: &skills::Files,
    category: &str,
    private: bool,
    name: &str,
    description: &str,
    commit: &str,
) -> Result<(Metadata, String), AppError> {
    let info = metadata::parse(
        files
            .get("SKILL.md")
            .ok_or_else(|| AppError::bad_request("技能包缺少 SKILL.md"))?,
    )?;
    let name = if name.trim().is_empty() {
        info.name
    } else {
        name.trim().into()
    };
    let description = if description.trim().is_empty() {
        info.description
    } else {
        description.trim().chars().take(1024).collect()
    };
    if name.is_empty() || description.is_empty() || name.chars().count() > 80 {
        return Err(AppError::bad_request(
            "技能需包含名称和简介，名称最长 80 个字符",
        ));
    }
    let version = if !info.version.is_empty() {
        info.version
    } else if !commit.is_empty() {
        commit.chars().take(12).collect()
    } else {
        "1".into()
    };
    Ok((
        Metadata {
            name,
            description,
            tag: tag(category),
            private,
            ..Default::default()
        },
        version,
    ))
}

pub(super) async fn upload(
    State(s): State<AppState>,
    body: Result<Multipart, MultipartRejection>,
) -> ApiResult<Value> {
    let invalid = || AppError::bad_request("请上传一个 Markdown 或 ZIP 技能文件并检查表单参数");
    let mut form = body.map_err(|_| invalid())?;
    let mut fields = HashMap::new();
    let mut file = None;
    while let Some(mut field) = form.next_field().await.map_err(|_| invalid())? {
        let key = field.name().unwrap_or("").to_owned();
        if key == "file" {
            if file.is_some() {
                return Err(invalid().into());
            }
            let name = field.file_name().unwrap_or_default().to_ascii_lowercase();
            let mut bytes = Vec::new();
            while let Some(chunk) = field.chunk().await.map_err(|_| invalid())? {
                if bytes.len() + chunk.len() > package::MAX_PACKAGE as usize {
                    return Err(AppError::new(413, "技能文件超过 200MB").into());
                }
                bytes.extend_from_slice(&chunk);
            }
            if name.is_empty() || bytes.is_empty() {
                return Err(invalid().into());
            }
            file = Some((name, bytes));
        } else {
            if !matches!(
                key.as_str(),
                "sourceType" | "name" | "description" | "tag" | "isPrivate"
            ) || fields.contains_key(&key)
            {
                return Err(invalid().into());
            }
            let mut bytes = Vec::new();
            while let Some(chunk) = field.chunk().await.map_err(|_| invalid())? {
                if bytes.len() + chunk.len() > 8192 {
                    return Err(invalid().into());
                }
                bytes.extend_from_slice(&chunk)
            }
            fields.insert(key, String::from_utf8(bytes).map_err(|_| invalid())?);
        }
    }
    let (name, bytes) = file.ok_or_else(invalid)?;
    let field = |key: &str| fields.get(key).map_or("", |v| v.trim());
    let private = match field("isPrivate").to_ascii_lowercase().as_str() {
        "" | "0" | "false" => false,
        "1" | "true" => true,
        _ => return Err(invalid().into()),
    };
    let kind = match field("sourceType").to_ascii_lowercase().as_str() {
        "markdown" => "markdown",
        "zip" => "zip",
        "" if name.ends_with(".md") || name.ends_with(".markdown") => "markdown",
        "" if name.ends_with(".zip") => "zip",
        _ => return Err(invalid().into()),
    };
    let files = if kind == "zip" {
        tokio::task::spawn_blocking(move || archive::unpack(bytes, "", None))
            .await
            .map_err(AppError::internal)??
    } else {
        skills::Files::from([("SKILL.md".into(), bytes)])
    };
    let (meta, version) = imported(
        &files,
        field("tag"),
        private,
        field("name"),
        field("description"),
        "",
    )?;
    let skill = skills::install(
        &s.db,
        &s.workspace_id,
        meta,
        Source {
            kind: kind.into(),
            ..Default::default()
        },
        &version,
        files,
    )
    .await
    .map_err(error)?;
    Ok(ok(json!({"skill":skill})))
}
