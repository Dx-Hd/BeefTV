use super::{ProjectError, Result, linked, media, valid_id};
use chrono::Utc;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, SqlitePool};
use std::collections::HashSet;
use uuid::Uuid;

const ROLES: &[&str] = &[
    "primary",
    "front",
    "side",
    "back",
    "turnaround_sheet",
    "expression_sheet",
];
pub(crate) const BUILTIN: &[&str] = &[
    "alloy", "ash", "ballad", "coral", "echo", "fable", "nova", "onyx", "sage", "shimmer", "verse",
    "marin", "cedar",
];
const INVALID: ProjectError = ProjectError::Invalid("角色或音色参数无效");

fn safe(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    ![
        "/api/resources/",
        "file://",
        "http://",
        "https://",
        "data:image/",
        "data:audio/",
        "data:video/",
        "authorization:",
        "authorization=",
        "bearer ",
        "cookie:",
        "cookie=",
        "token=",
        "api_key=",
        "api_key:",
        "api-key:",
        "api-key=",
        "apikey=",
        "apikey:",
        "secretkey=",
        "secretkey:",
        "secret_key=",
        "secret_key:",
        "password=",
        "password:",
    ]
    .iter()
    .any(|p| lower.contains(p))
}

fn definition(input: &Value, strict: bool) -> Result<Value> {
    if strict && !input.is_object() {
        return Err(INVALID);
    }
    let mut result = json!({});
    for key in [
        "role",
        "appearance",
        "physique",
        "clothing",
        "personality",
        "props",
        "consistencyPrompt",
        "multiViewPrompt",
        "voiceLanguage",
        "voiceAge",
        "voiceTimbre",
        "aliases",
    ] {
        let value = &input[key];
        if value.is_null() {
            continue;
        }
        let valid = if key == "aliases" {
            value
                .as_array()
                .is_some_and(|a| a.iter().all(|s| s.as_str().is_some_and(safe)))
        } else {
            value.as_str().is_some_and(safe)
        };
        if valid {
            result[key] = value.clone();
        } else if strict {
            return Err(INVALID);
        }
    }
    Ok(result)
}

pub(crate) fn audio_mime(s: &str) -> bool {
    matches!(
        s.split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "audio/mpeg"
            | "audio/mp3"
            | "audio/x-mpeg"
            | "audio/wav"
            | "audio/x-wav"
            | "audio/wave"
            | "audio/vnd.wave"
            | "audio/x-pn-wav"
            | "audio/mp4"
            | "audio/m4a"
            | "audio/x-m4a"
            | "audio/aac"
            | "audio/aacp"
            | "audio/flac"
            | "audio/x-flac"
            | "audio/ogg"
            | "application/ogg"
            | "audio/opus"
            | "audio/webm"
    )
}

pub(crate) async fn voice_list(db: &mut SqliteConnection, team: &str) -> Result<Vec<Value>> {
    let rows=sqlx::query(
        "SELECT v.id,v.name,v.provider,v.voice_key,COALESCE(v.language,'') language,COALESCE(v.timbre,'') timbre,
          COALESCE(v.sample_resource_id,'') sample,COALESCE(v.compatible_models_json,'[]') models,COALESCE(r.mime_type,'') mime
         FROM voice_profiles v LEFT JOIN resources r ON r.id=v.sample_resource_id AND r.user_id=v.user_id
            AND r.kind='audio' AND r.status='ready'
         WHERE v.user_id=? AND v.status='active' ORDER BY v.created_at,v.id",
    ).bind(team).fetch_all(db).await?;
    let mut items = Vec::new();
    let mut keys = HashSet::new();
    for r in rows {
        let s = |key: &str| r.try_get::<String, _>(key);
        let (key, sample, provider) = (s("voice_key")?, s("sample")?, s("provider")?);
        if key.is_empty()
            || (!sample.is_empty()
                && (key != format!("sample:{sample}") || !audio_mime(&s("mime")?)))
            || (sample.is_empty() && (key.starts_with("sample:") || provider == "user_upload"))
        {
            continue;
        }
        let mut profile = json!({"id":s("id")?,"name":s("name")?,"provider":provider,"voiceKey":key,
            "language":s("language")?,"timbre":s("timbre")?,"status":"active"});
        if !safe(&profile.to_string()) {
            continue;
        }
        if !sample.is_empty() {
            profile["sampleResourceId"] = json!(sample);
        }
        let mut models = serde_json::from_str::<Vec<String>>(&s("models")?).unwrap_or_default();
        models.retain(|m| safe(m));
        profile["compatibleModels"] = json!(models);
        if provider == "openai_compatible" {
            keys.insert(key);
        }
        items.push(profile);
    }
    for key in BUILTIN {
        if keys.contains(*key) {
            continue;
        }
        let name = format!("{}{}", key[..1].to_uppercase(), &key[1..]);
        items.push(json!({"id":format!("builtin:{key}"),"name":name,"voiceKey":key,"provider":"openai_compatible",
            "language":"多语言","timbre":"","compatibleModels":[],"status":"active"}));
    }
    Ok(items)
}

pub async fn voices(pool: &SqlitePool, team: &str, canvas: &str, project: &str) -> Result<Value> {
    let mut tx = pool.begin().await?;
    linked(&mut tx, team, canvas, project, false).await?;
    let items = voice_list(&mut tx, team).await?;
    tx.commit().await?;
    Ok(json!({"items":items}))
}

async fn bind_profile(db: &mut SqliteConnection, team: &str, req: &Value) -> Result<String> {
    let read = |key: &str| req[key].as_str().unwrap_or("").trim();
    let (id, sample) = (read("voiceProfileId"), read("sampleResourceId"));
    if id.is_empty() == sample.is_empty() || !safe(read("voiceName")) {
        return Err(INVALID);
    }
    let (provider, key, name) = if !sample.is_empty() {
        if !valid_id(sample) || !audio_mime(&media(db, team, sample, "audio").await?) {
            return Err(INVALID);
        }
        let name = if read("voiceName").is_empty() {
            "角色样音"
        } else {
            read("voiceName")
        };
        ("user_upload", format!("sample:{sample}"), name.to_owned())
    } else if let Some(key) = id.strip_prefix("builtin:") {
        if !BUILTIN.contains(&key) {
            return Err(INVALID);
        }
        (
            "openai_compatible",
            key.to_owned(),
            format!("{}{}", key[..1].to_uppercase(), &key[1..]),
        )
    } else {
        if voice_list(db, team)
            .await?
            .iter()
            .any(|item| item["id"] == id)
        {
            return Ok(id.to_owned());
        }
        return Err(ProjectError::NotFound);
    };
    let now = Utc::now().to_rfc3339();
    sqlx::query(
        "INSERT INTO voice_profiles(id,user_id,name,provider,voice_key,language,timbre,sample_resource_id,
        compatible_models_json,status,created_at,updated_at) VALUES (?,?,?,?,?,'多语言','',?,'[]','active',?,?)
        ON CONFLICT(user_id,provider,voice_key) DO NOTHING",
    ).bind(Uuid::new_v4().to_string()).bind(team).bind(name).bind(provider).bind(&key).bind(sample)
        .bind(&now).bind(&now).execute(&mut *db).await?;
    sqlx::query_scalar(
        "SELECT id FROM voice_profiles WHERE user_id=? AND provider=? AND voice_key=? AND status='active'
        AND COALESCE(sample_resource_id,'')=?",
    ).bind(team).bind(provider).bind(key).bind(sample).fetch_optional(db).await?.ok_or(INVALID)
}

pub(crate) async fn read_card(
    db: &mut SqliteConnection,
    team: &str,
    project: &str,
    asset: &str,
    version: Option<&str>,
    personal: bool,
) -> Result<Value> {
    let row=sqlx::query(
        "SELECT a.title,a.status,a.primary_version_id,CAST(a.updated_at AS TEXT) updated,
         COALESCE(l.folder_id,'') folder,COALESCE(l.position,0) position,v.id,v.version,v.definition_json,
         (SELECT COUNT(*) FROM asset_versions WHERE asset_id=a.id) versions,b.voice_profile_id,
         COALESCE(b.instructions,'') instructions FROM assets a JOIN project_asset_links l ON a.id=l.asset_id
         JOIN asset_versions v ON v.asset_id=a.id AND v.id=COALESCE(?,a.primary_version_id)
         LEFT JOIN character_voice_bindings b ON b.asset_version_id=v.id
         WHERE a.id=? AND a.user_id=? AND l.project_id=? AND a.category='character'
         AND a.status<>'archived' AND v.status<>'archived'",
    ).bind(version.filter(|s|!s.is_empty())).bind(asset).bind(team).bind(project)
        .fetch_optional(&mut *db).await?.ok_or(ProjectError::NotFound)?;
    let version: String = row.try_get("id")?;
    let raw: String = row.try_get("definition_json")?;
    let fields = if personal {
        serde_json::from_str::<Value>(&raw)?
    } else {
        definition(&serde_json::from_str(&raw)?, false)?
    };
    let reps:Vec<(String,String,String)>=sqlx::query_as(
        "SELECT a.id,a.role,a.resource_id FROM asset_representations a JOIN resources r ON r.id=a.resource_id
         WHERE a.asset_version_id=? AND a.media_type='image' AND r.user_id=? AND r.status='ready' AND r.kind='image'
         ORDER BY a.created_at,a.id",
    ).bind(&version).bind(team).fetch_all(&mut *db).await?;
    let reps: Vec<_> = reps.into_iter().filter(|(id, _, _)| safe(id)).collect();
    let roles: HashSet<_> = reps
        .iter()
        .filter_map(|(_, role, _)| ROLES.contains(&role.as_str()).then_some(role.as_str()))
        .collect();
    let visual = if roles.contains("turnaround_sheet")
        || ["front", "side", "back"].iter().all(|k| roles.contains(k))
    {
        "ready"
    } else if roles.is_empty() {
        "missing"
    } else {
        "partial"
    };
    let reps: Vec<_> = reps
        .iter()
        .filter(|(_, role, _)| roles.contains(role.as_str()))
        .map(|(id, role, r)| json!({"id":id,"role":role,"resourceId":r,"mediaType":"image"}))
        .collect();
    let mut card = json!({"versionId":version,"version":row.try_get::<i64,_>("version")?,"definition":fields,
        "representations":reps,"visualStatus":visual,"voiceStatus":"missing"});
    if let Some(profile) = row.try_get::<Option<String>, _>("voice_profile_id")? {
        if let Some(voice) = voice_list(db, team)
            .await?
            .into_iter()
            .find(|v| v["id"] == profile)
        {
            let instructions: String = row.try_get("instructions")?;
            card["voice"] = json!({"profile":voice,"instructions":if safe(&instructions){&instructions}else{""}});
            card["voiceStatus"] = json!("ready");
        } else {
            card["voiceStatus"] = json!("unavailable");
        }
    }
    let title: String = row.try_get("title")?;
    let info = json!({"id":asset,"title":if safe(&title){title}else{String::new()},"mediaType":"entity",
        "category":"character","status":row.try_get::<String,_>("status")?,"primaryVersionId":row.try_get::<String,_>("primary_version_id")?,
        "versionCount":row.try_get::<i64,_>("versions")?,"position":row.try_get::<i64,_>("position")?,
        "folderId":row.try_get::<String,_>("folder")?,"usages":[],"updatedAt":row.try_get::<String,_>("updated")?,"character":card});
    Ok(json!({"asset":info,"character":card}))
}

pub async fn character_in(
    db: &mut SqliteConnection,
    team: &str,
    canvas: &str,
    project: &str,
    asset: &str,
    version: Option<&str>,
) -> Result<Value> {
    linked(db, team, canvas, project, false).await?;
    read_card(db, team, project, asset, version, false).await
}

pub async fn character(
    pool: &SqlitePool,
    team: &str,
    canvas: &str,
    project: &str,
    asset: &str,
    version: Option<&str>,
) -> Result<Value> {
    let mut tx = pool.begin().await?;
    let detail = character_in(&mut tx, team, canvas, project, asset, version).await?;
    tx.commit().await?;
    Ok(detail)
}

pub async fn characters(
    pool: &SqlitePool,
    team: &str,
    canvas: &str,
    project: &str,
) -> Result<Value> {
    let mut tx = pool.begin().await?;
    linked(&mut tx, team, canvas, project, false).await?;
    let ids:Vec<String>=sqlx::query_scalar(
        "SELECT a.id FROM assets a JOIN project_asset_links l ON a.id=l.asset_id WHERE a.user_id=? AND l.project_id=?
         AND a.category='character' AND a.status<>'archived' ORDER BY l.position,l.created_at,a.id",
    ).bind(team).bind(project).fetch_all(&mut *tx).await?;
    let mut items = Vec::new();
    for asset in ids {
        items.push(read_card(&mut tx, team, project, &asset, None, false).await?);
    }
    tx.commit().await?;
    Ok(json!({"items":items}))
}

pub enum Change {
    Create,
    Edit,
    Images,
    Bind,
    Unbind,
}

pub async fn edit_character(
    pool: &SqlitePool,
    team: &str,
    project: &str,
    asset: &str,
    action: Change,
    req: Value,
) -> Result<Value> {
    let canvas = req["canvasId"].as_str().ok_or(INVALID)?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    linked(&mut tx, team, canvas, project, true).await?;
    let result = write(&mut tx, team, project, asset, action, &req, false).await?;
    tx.commit().await?;
    Ok(result)
}

pub(crate) async fn write(
    tx: &mut SqliteConnection,
    team: &str,
    project: &str,
    asset: &str,
    action: Change,
    req: &Value,
    personal: bool,
) -> Result<Value> {
    let create = matches!(action, Change::Create);
    let id = if create {
        Uuid::new_v4().to_string()
    } else {
        asset.to_owned()
    };
    let old = if create {
        Value::Null
    } else {
        read_card(tx, team, project, &id, None, personal).await?
    };
    let before = old["character"]["versionId"].as_str().unwrap_or("");
    if !create
        && (before.is_empty()
            || ((!personal || req.get("versionId").is_some()) && req["versionId"] != before))
    {
        return Err(ProjectError::Conflict("角色版本已变化，请刷新后重试"));
    }
    let source = if matches!(action, Change::Create | Change::Edit) {
        req
    } else {
        &old["character"]
    };
    let name = if matches!(action, Change::Create | Change::Edit) {
        req["name"].as_str()
    } else {
        old["asset"]["title"].as_str()
    }
    .map(str::trim)
    .filter(|s| !s.is_empty() && safe(s))
    .ok_or(INVALID)?;
    let fields = if personal {
        match &source["definition"] {
            Value::Null => json!({}),
            v @ Value::Object(_) => v.clone(),
            _ => return Err(INVALID),
        }
    } else {
        definition(&source["definition"], true)?
    };
    let version = Uuid::new_v4().to_string();
    let next: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(version),0)+1 FROM asset_versions WHERE asset_id=?",
    )
    .bind(&id)
    .fetch_one(&mut *tx)
    .await?;
    let stamp = Utc::now().to_rfc3339();
    let created: Option<String> =
        sqlx::query_scalar("SELECT CAST(created_at AS TEXT) FROM assets WHERE id=? AND user_id=?")
            .bind(&id)
            .bind(team)
            .fetch_optional(&mut *tx)
            .await?;
    let payload=json!({"id":id,"kind":"entity","category":"character","status":"confirmed","title":name,
        "primaryVersionId":version,"data":{"definition":fields},"tags":[],"coverUrl":"","createdAt":created.unwrap_or_else(||stamp.clone()),"updatedAt":stamp}).to_string();
    if create {
        sqlx::query("INSERT INTO assets(id,user_id,kind,category,status,primary_version_id,title,payload_json,created_at,updated_at)
            VALUES(?,?,'entity','character','confirmed',?,?,?,?,?)")
            .bind(&id).bind(team).bind(&version).bind(name).bind(&payload).bind(&stamp).bind(&stamp).execute(&mut *tx).await?;
        sqlx::query(
            "INSERT INTO project_asset_links(id,project_id,asset_id,folder_id,position,created_at)
            SELECT ?,?,?,'',COALESCE(MAX(position),-1)+1,? FROM project_asset_links WHERE project_id=? AND COALESCE(folder_id,'')=''",
        )
        .bind(Uuid::new_v4().to_string())
        .bind(project)
        .bind(&id)
        .bind(&stamp)
        .bind(project)
        .execute(&mut *tx)
        .await?;
    } else {
        let result = sqlx::query(
            "UPDATE assets SET title=?,primary_version_id=?,payload_json=?,updated_at=?,status='confirmed'
            WHERE id=? AND user_id=? AND primary_version_id=?",
        )
        .bind(name)
        .bind(&version)
        .bind(payload)
        .bind(&stamp)
        .bind(&id)
        .bind(team)
        .bind(before)
        .execute(&mut *tx)
        .await?;
        if result.rows_affected() != 1 {
            return Err(ProjectError::Conflict("角色版本已变化"));
        }
    }
    sqlx::query("INSERT INTO asset_versions(id,asset_id,version,status,definition_json,created_at,updated_at,prompt,note)
        VALUES(?,?,?,'confirmed',?,?,?,COALESCE((SELECT prompt FROM asset_versions WHERE id=?),''),COALESCE((SELECT note FROM asset_versions WHERE id=?),''))")
        .bind(&version).bind(&id).bind(next).bind(fields.to_string())
        .bind(&stamp).bind(&stamp).bind(before).bind(before).execute(&mut *tx).await?;
    let replacing = matches!(action, Change::Images);
    let images = if replacing {
        req["representations"]
            .as_array()
            .filter(|a| !a.is_empty() && a.len() <= 8)
            .ok_or(INVALID)?
            .as_slice()
    } else {
        old["character"]["representations"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default()
    };
    let mut roles = HashSet::new();
    let operation = Uuid::new_v4().to_string();
    for image in images {
        let role = image["role"]
            .as_str()
            .filter(|s| ROLES.contains(s))
            .ok_or(INVALID)?;
        if !roles.insert(role) {
            return Err(ProjectError::Invalid("角色造型视角重复"));
        }
        let resource = image["resourceId"].as_str().ok_or(INVALID)?;
        media(tx, team, resource, "image").await?;
        let metadata = if replacing && personal {
            if !image["metadata"].is_null() && !image["metadata"].is_object() {
                return Err(INVALID);
            }
            Some(image["metadata"].to_string())
        } else {
            None
        };
        sqlx::query("INSERT INTO asset_representations(id,asset_version_id,resource_id,media_type,role,created_at,task_id,metadata_json)
            VALUES(?,?,?,'image',?,?,?,COALESCE(?,(SELECT metadata_json FROM asset_representations WHERE asset_version_id=? AND role=?),'{}'))")
            .bind(Uuid::new_v4().to_string()).bind(&version).bind(resource)
            .bind(role).bind(&stamp).bind(&operation).bind(metadata).bind(before).bind(role).execute(&mut *tx).await?;
    }
    let voice = match action {
        Change::Bind => Some(bind_profile(tx, team, req).await?),
        Change::Unbind => None,
        _ => old["character"]["voice"]["profile"]["id"]
            .as_str()
            .map(str::to_owned),
    };
    if let Some(profile) = voice {
        let instructions = if matches!(action, Change::Bind) {
            req["instructions"].as_str().unwrap_or("").trim()
        } else {
            old["character"]["voice"]["instructions"]
                .as_str()
                .unwrap_or("")
        };
        if !safe(instructions)
            || (!personal && matches!(action, Change::Bind) && !instructions.is_empty())
        {
            return Err(INVALID);
        }
        sqlx::query("INSERT INTO character_voice_bindings(id,asset_version_id,voice_profile_id,created_at,updated_at,instructions)
            VALUES(?,?,?,?,?,?)").bind(Uuid::new_v4().to_string()).bind(&version).bind(profile)
            .bind(&stamp).bind(&stamp).bind(instructions).execute(&mut *tx).await?;
    }
    read_card(tx, team, project, &id, None, personal).await
}
