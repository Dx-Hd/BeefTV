//! 按 Go 的 path + NUL + bytes + NUL 顺序验整包及每个条目，不解压到用户目录。
use super::*;
use std::{
    collections::HashSet,
    fs,
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

pub const MAX_PACKAGE: u64 = 200 << 20;
pub const MAX_ARCHIVE: u64 = 100 << 20;
pub const MAX_TEXT: usize = 256 << 10;
pub const MAX_FILES: usize = 16384;

// zip::ZipArchive 以文件名建索引，重名条目会被折叠。核对尾记录数量防止重复文件蒙混过关。
pub fn archive_count(input: &mut (impl Read + Seek)) -> Result<usize> {
    let size = input.seek(SeekFrom::End(0)).map_err(|_| mismatch())?;
    let n = size.min(65535 + 22) as usize;
    let mut tail = vec![0; n];
    input
        .seek(SeekFrom::End(-(n as i64)))
        .map_err(|_| mismatch())?;
    input.read_exact(&mut tail).map_err(|_| mismatch())?;
    input.rewind().map_err(|_| mismatch())?;
    let eocd = tail
        .windows(22)
        .enumerate()
        .rev()
        .find_map(|(i, w)| {
            (w.starts_with(b"PK\x05\x06")
                && i + 22 + usize::from(u16::from_le_bytes([w[20], w[21]])) == n)
                .then_some(w)
        })
        .ok_or_else(mismatch)?;
    let count = usize::from(u16::from_le_bytes([eocd[10], eocd[11]]));
    if !(1..=MAX_FILES).contains(&count) || eocd[4..8] != [0; 4] || eocd[8..10] != eocd[10..12] {
        return Err(mismatch());
    }
    Ok(count)
}

#[derive(Clone, Debug, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct File {
    pub path: String,
    pub kind: String,
    pub mime_type: String,
    pub size: i64,
    pub sha256: String,
}

#[derive(sqlx::FromRow)]
struct Version {
    name: String,
    description: String,
    version_label: String,
    content_hash: String,
    package_key: String,
    entry_path: String,
    file_count: i64,
    total_bytes: i64,
    owner_id: String,
}

pub(crate) enum Capture {
    Agent(String, bool),
    TextFiles(Vec<String>),
    Manifest,
    Single(String),
    All,
    Search,
}

pub const MAX_PREVIEW: i64 = 512 << 10;
impl File {
    pub fn preview(&self) -> bool {
        self.mime_type.starts_with("text/")
            || ["json", "yaml", "toml"]
                .iter()
                .any(|v| self.mime_type.contains(v))
            || matches!(kind(&self.path), "markdown" | "code")
    }
}
pub struct Package {
    pub contents: std::collections::BTreeMap<String, Vec<u8>>,
    pub pin: Pin,
    pub description: String,
    pub owner: String,
    pub files: Vec<File>,
    pub entry: String,
    pub selected: Vec<u8>,
    pub archive_hash: String,
}

pub fn kind(path: &str) -> &'static str {
    match path
        .rsplit('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "md" | "mdx" | "markdown" => "markdown",
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" => "image",
        "mp4" | "webm" | "mov" => "video",
        "mp3" | "wav" | "m4a" | "ogg" => "audio",
        "py" | "js" | "cjs" | "mjs" | "ts" | "tsx" | "jsx" | "go" | "sh" | "bash" | "json"
        | "yaml" | "yml" | "toml" | "html" | "css" => "code",
        "txt" | "csv" => "text",
        _ => "binary",
    }
}
pub fn mime(path: &str, body: &[u8]) -> &'static str {
    if kind(path) == "markdown" {
        return "text/markdown";
    }
    mime_guess::from_path(path).first_raw().unwrap_or_else(|| {
        if !body.contains(&0) && std::str::from_utf8(body).is_ok() {
            "text/plain"
        } else {
            "application/octet-stream"
        }
    })
}
pub fn valid_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 512
        && !path.contains(['\\', ':', '<', '>', '"', '|', '?', '*'])
        && !path.chars().any(char::is_control)
        && path.split('/').all(|part| {
            let device = part.split('.').next().unwrap_or("").to_ascii_uppercase();
            !part.is_empty()
                && part.trim() == part
                && !part.starts_with('.')
                && !part.ends_with('.')
                && part != "__MACOSX"
                && !matches!(device.as_str(), "CON" | "PRN" | "AUX" | "NUL")
                && !(device.len() == 4
                    && (device.starts_with("COM") || device.starts_with("LPT"))
                    && matches!(device.as_bytes()[3], b'1'..=b'9'))
        })
}
pub fn script(path: &str) -> bool {
    valid_path(path) && (path.starts_with("scripts/") || path.starts_with("script/"))
}
/// 停用技能时同步撤掉其脚本的会话授权，防止下次启用时复用过期确认。
pub(crate) async fn revoke(
    c: &mut SqliteConnection,
    user: Option<&str>,
    skill: &str,
) -> Result<()> {
    sqlx::query("DELETE FROM rs_assistant_script_permissions WHERE (?1 IS NULL OR user_id=?1) AND EXISTS(
        SELECT 1 FROM rs_assistant_script_proposals p WHERE p.user_id=rs_assistant_script_permissions.user_id
         AND p.request_hash=rs_assistant_script_permissions.digest AND json_extract(p.proposal_json,'$.skillId')=?2)")
        .bind(user).bind(skill).execute(&mut *c).await?;
    sqlx::query("UPDATE rs_assistant_script_proposals SET status='skipped',result_json=?,updated_at=?,input_sealed=''
        WHERE (?3 IS NULL OR user_id=?3) AND status='pending' AND json_extract(proposal_json,'$.skillId')=?4")
        .bind(context::skipped().to_string()).bind(now()).bind(user).bind(skill).execute(c).await?;
    Ok(())
}
pub fn interpreter(path: &str) -> Option<&'static str> {
    if !script(path) {
        return None;
    }
    match path.rsplit_once('.')?.1.to_ascii_lowercase().as_str() {
        "js" | "cjs" | "mjs" => Some("node"),
        "py" => Some("python3"),
        "sh" | "bash" => Some("bash"),
        _ => None,
    }
}
pub fn mismatch() -> Error {
    Error::conflict(
        "skill_package_changed",
        "技能版本或文件校验失败，请重新安装或选择技能",
    )
}
fn too_large() -> Error {
    Error::bad("skill_instruction_too_large", "技能文件超过允许的读取长度")
}
fn inaccessible() -> Error {
    Error::denied("技能不可用或此账号未安装所选技能")
}

pub fn archive_path(root: &Path, skill: &str, version: &str, create: bool) -> Result<PathBuf> {
    if !valid_id(skill) || !valid_id(version) {
        return Err(invalid_pin());
    }
    let base = fs::canonicalize(root).map_err(|_| mismatch())?;
    let mut directory = base.clone();
    for part in ["skill-packages", skill] {
        directory.push(part);
        if create
            && let Err(e) = fs::create_dir(&directory)
            && e.kind() != std::io::ErrorKind::AlreadyExists
        {
            return Err(Error::stored());
        }
        if !fs::symlink_metadata(&directory).is_ok_and(|meta| meta.file_type().is_dir())
            || fs::canonicalize(&directory).map_err(|_| mismatch())? != directory
        {
            return Err(mismatch());
        }
    }
    let file = directory.join(format!("{version}.zip"));
    if !create
        && !fs::symlink_metadata(&file).is_ok_and(|meta| {
            meta.file_type().is_file() && meta.len() > 0 && meta.len() <= MAX_PACKAGE + (1 << 20)
        })
    {
        return Err(mismatch());
    }
    Ok(file)
}

fn verify(
    root: &Path,
    mut pin: Pin,
    version: Version,
    files: Vec<File>,
    capture: Capture,
) -> Result<Package> {
    let (selected, publication, agent) = match &capture {
        Capture::Agent(path, publication) => (path.as_str(), *publication, true),
        Capture::TextFiles(paths) => {
            if paths.len() > 3
                || paths.iter().any(|p| {
                    !files
                        .iter()
                        .any(|f| f.path == *p && f.preview() && !script(p))
                })
            {
                return Err(Error::bad("invalid_skill_path", "仅可读取包内的参考文档"));
            }
            ("", false, true)
        }
        Capture::Single(path) => (path.as_str(), false, false),
        _ => ("", false, false),
    };
    if version.content_hash != pin.content_hash
        || version.entry_path != "SKILL.md"
        || version.package_key != format!("{}/{}.zip", pin.skill_id, pin.version_id)
        || version.file_count != files.len() as i64
        || version.total_bytes < 0
        || version.total_bytes > MAX_PACKAGE as i64
        || files.is_empty()
    {
        return Err(mismatch());
    }
    if !selected.is_empty() && (!valid_path(selected) || !files.iter().any(|f| f.path == selected))
    {
        return Err(Error::bad("invalid_skill_path", "指定文件不在所选技能包中"));
    }
    let path = archive_path(root, &pin.skill_id, &pin.version_id, false)?;
    let mut raw = fs::File::open(&path).map_err(|_| mismatch())?;
    let archive_hash = if publication {
        if !raw.metadata().is_ok_and(|m| m.len() <= MAX_ARCHIVE) {
            return Err(too_large());
        }
        let mut hash = Sha256::new();
        std::io::copy(&mut raw, &mut hash).map_err(|_| mismatch())?;
        raw.rewind().map_err(|_| mismatch())?;
        hex::encode(hash.finalize())
    } else {
        String::new()
    };
    let count = archive_count(&mut raw)?;
    let mut archive = ZipArchive::new(raw).map_err(|_| mismatch())?;
    if archive.len() != count || archive.len() != files.len() {
        return Err(mismatch());
    }
    let mut hash = Sha256::new();
    let mut names = HashSet::new();
    let mut total = 0i64;
    let mut entry = Vec::new();
    let mut content = Vec::new();
    let mut contents = std::collections::BTreeMap::new();
    let mut buf = vec![0; 65536];
    for file in &files {
        if !valid_path(&file.path)
            || !names.insert(file.path.to_lowercase())
            || file.size < 0
            || file.size > version.total_bytes - total
        {
            return Err(mismatch());
        }
        if publication {
            let path = file.path.to_ascii_lowercase();
            if path.split('/').any(|part| {
                matches!(part, "node_modules" | "id_rsa" | "id_ed25519")
                    || part.ends_with(".pem")
                    || part.ends_with(".key")
            }) {
                return Err(Error::bad(
                    "private_skill_data",
                    "请移除私有配置或密钥后再投稿",
                ));
            }
        }
        let mut item = archive.by_name(&file.path).map_err(|_| mismatch())?;
        if !item.is_file()
            || item.enclosed_name().is_none()
            || item
                .unix_mode()
                .is_some_and(|m| !matches!(m & 0o170000, 0 | 0o100000))
            || item.size() != file.size as u64
        {
            return Err(mismatch());
        }
        let selected_text =
            matches!(&capture, Capture::TextFiles(paths) if paths.contains(&file.path));
        let keep = selected_text
            || matches!(capture, Capture::All)
            || (matches!(capture, Capture::Search) && file.preview() && file.size <= MAX_PREVIEW);
        let mut bytes = Vec::new();
        if agent
            && (file.path == "SKILL.md" || file.path == selected || selected_text)
            && file.size > MAX_TEXT as i64
        {
            return Err(too_large());
        }
        let mut file_hash = Sha256::new();
        hash.update(file.path.as_bytes());
        hash.update([0]);
        let mut count = 0i64;
        let mut overlap = String::new();
        loop {
            let n = item.read(&mut buf).map_err(|_| mismatch())?;
            if n == 0 {
                break;
            }
            count += n as i64;
            if count > file.size {
                return Err(mismatch());
            }
            hash.update(&buf[..n]);
            file_hash.update(&buf[..n]);
            if keep {
                bytes.extend_from_slice(&buf[..n]);
            }
            if file.path == "SKILL.md" {
                entry.extend_from_slice(&buf[..n]);
            }
            if file.path == selected {
                content.extend_from_slice(&buf[..n]);
            }
            if publication {
                overlap.push_str(&String::from_utf8_lossy(&buf[..n]));
                if private_data(&overlap) {
                    return Err(Error::bad(
                        "private_skill_data",
                        "投稿包含私有配置或密钥，请先移除",
                    ));
                }
                let mut from = overlap.len().saturating_sub(256);
                while !overlap.is_char_boundary(from) {
                    from += 1;
                }
                overlap.drain(..from);
            }
        }
        if count != file.size || hex::encode(file_hash.finalize()) != file.sha256 {
            return Err(mismatch());
        }
        hash.update([0]);
        if keep {
            contents.insert(file.path.clone(), bytes);
        }
        total += count;
    }
    if total != version.total_bytes || hex::encode(hash.finalize()) != pin.content_hash {
        return Err(mismatch());
    }
    let entry = String::from_utf8(entry).map_err(|_| mismatch())?;
    if entry.trim().is_empty() {
        return Err(mismatch());
    }
    pin.skill_name = version.name;
    pin.version = version.version_label;
    Ok(Package {
        contents,
        pin,
        description: version.description,
        owner: version.owner_id,
        files,
        entry,
        selected: content,
        archive_hash,
    })
}

pub async fn resolve(
    c: &mut SqliteConnection,
    dir: &Path,
    user: &str,
    pin: &Pin,
    selected: &str,
    publication: bool,
) -> Result<Package> {
    read_checked(
        c,
        dir,
        Some(user),
        pin,
        Capture::Agent(selected.into(), publication),
    )
    .await
}

// 唯一的无“已启用”读取入口，仅供仓储在同一事务完成可见性 / 版本所有权校验后使用。
pub(crate) async fn library(
    c: &mut SqliteConnection,
    dir: &Path,
    pin: &Pin,
    capture: Capture,
) -> Result<Package> {
    read_checked(c, dir, None, pin, capture).await
}
async fn read_checked(
    c: &mut SqliteConnection,
    dir: &Path,
    user: Option<&str>,
    pin: &Pin,
    capture: Capture,
) -> Result<Package> {
    let version:Version=sqlx::query_as(
        "SELECT s.name,coalesce(s.description,'') description,coalesce(v.version_label,'') version_label,v.content_hash,v.package_key,
           v.entry_path,v.file_count,v.total_bytes,coalesce(s.owner_id,'') owner_id
         FROM skills s JOIN skill_versions v ON v.skill_id=s.id AND v.id=?3
         WHERE s.id=?2 AND s.status=1 AND (?1 IS NULL OR (
           (s.owner_id=?1 OR s.is_private=0) AND EXISTS(SELECT 1 FROM user_skill_states u
               WHERE u.user_id=?1 AND u.skill_id=s.id AND u.added=1)))",
    ).bind(user).bind(&pin.skill_id).bind(&pin.version_id).fetch_optional(&mut *c).await?.ok_or_else(inaccessible)?;
    if matches!(capture, Capture::Agent(_, true)) && Some(version.owner_id.as_str()) != user {
        return Err(inaccessible());
    }
    let files = manifest_in(c, &pin.version_id).await?;
    let (dir, pin) = (dir.to_owned(), pin.clone());
    tokio::task::spawn_blocking(move || verify(&dir, pin, version, files, capture))
        .await
        .map_err(|_| Error::stored())?
}

pub(crate) async fn manifest_in(c: &mut SqliteConnection, version: &str) -> Result<Vec<File>> {
    let mut files: Vec<File> = sqlx::query_as(
        "SELECT path,coalesce(kind,'') AS kind,coalesce(mime_type,'') AS mime_type,size,sha256
        FROM skill_files WHERE skill_version_id=? ORDER BY path COLLATE BINARY",
    )
    .bind(version)
    .fetch_all(c)
    .await?;
    for file in &mut files {
        if matches!(file.kind.as_str(), "entry" | "reference" | "script" | "") {
            file.kind = kind(&file.path).into();
        }
    }
    Ok(files)
}

fn private_data(data: &str) -> bool {
    let text = data.to_ascii_lowercase();
    (text.contains("\"market\"") && text.contains("\"devicecode\""))
        || [
            "btvpub_",
            "private key-----",
            "authorization: bearer ",
            "api_key=",
            "api-key: ",
            "github_pat_",
            "ghp_",
            "aws_secret_access_key",
            "x-goog-api-key",
        ]
        .iter()
        .any(|s| text.contains(s))
}

pub async fn catalog(
    db: &Database,
    user: &str,
    filter: &str,
    search: &str,
    offset: usize,
    limit: usize,
) -> Result<Value> {
    let rows:Vec<(String,String,String,String,String,String)>=sqlx::query_as(
        "SELECT s.id,v.id,v.content_hash,s.name,coalesce(s.description,''),v.version_label
         FROM skills s JOIN user_skill_states u ON u.skill_id=s.id AND u.user_id=?1 AND u.added=1
          JOIN skill_versions v ON v.skill_id=s.id AND v.id=coalesce(nullif(u.installed_version_id,''),s.current_version_id)
         WHERE s.status=1 AND (s.is_private=0 OR s.owner_id=?1) AND (?2='' OR s.id=?2)
         ORDER BY s.name,s.id")
        .bind(user).bind(filter).fetch_all(db.pool()).await?;
    let q = search.trim().to_lowercase();
    let items=rows.into_iter().filter(|r|format!("{}\n{}",r.3,r.4).to_lowercase().contains(&q))
        .map(|(skill,version_id,hash,name,mut description,version)|{
            if description.chars().count()>300{description=description.chars().take(300).collect();description.push('…');}
            json!({"pin":{"skillId":skill,"versionId":version_id,"contentHash":hash,"skillName":name,"version":version},"name":name,"description":description,"version":version})
        }).collect::<Vec<_>>();
    let total = items.len();
    Ok(
        json!({"skills":items.into_iter().skip(offset).take(limit).collect::<Vec<_>>(),"total":total,"offset":offset.min(total),"limit":limit}),
    )
}

pub fn write_archive(
    dir: &Path,
    pin: &Pin,
    files: &std::collections::BTreeMap<String, Vec<u8>>,
) -> Result<PathBuf> {
    let path = archive_path(dir, &pin.skill_id, &pin.version_id, true)?;
    let file = fs::File::create_new(&path).map_err(|_| Error::stored())?;
    let result = (|| -> Result<()> {
        let mut archive = ZipWriter::new(file);
        for (name, bytes) in files {
            if !valid_path(name) {
                return Err(mismatch());
            }
            archive
                .start_file(
                    name,
                    SimpleFileOptions::default()
                        .compression_method(zip::CompressionMethod::Deflated),
                )
                .map_err(|_| Error::stored())?;
            archive.write_all(bytes).map_err(|_| Error::stored())?;
        }
        let output = archive.finish().map_err(|_| Error::stored())?;
        if output.metadata().map_err(|_| Error::stored())?.len() > MAX_PACKAGE + (1 << 20) {
            return Err(too_large());
        }
        output.sync_all().map_err(|_| Error::stored())?;
        Ok(())
    })();
    if let Err(e) = result {
        let _ = fs::remove_file(&path);
        return Err(e);
    }
    Ok(path)
}
