use super::{
    archive::{self, Files},
    snapshot, *,
};
use std::path::{Path, PathBuf};

/// 注册表中的路径只表示旧布局，任何文件操作都从本次传入的根目录出发。
fn locator(raw: &str) -> Result<String> {
    if raw.chars().any(char::is_control) || raw.split(['/', '\\']).any(|part| part == "..") {
        return Err(invalid());
    }
    Ok(raw.replace('\\', "/"))
}

pub(super) fn blob_name(r: &Record) -> Result<&str> {
    let raw = locator(&r.package_path)?;
    let name = file_name(&r.package_path);
    let (digest, extension) = name.rsplit_once('.').ok_or_else(invalid)?;
    if digest != r.package_sha256
        || digest.len() != 64
        || !digest.bytes().all(|c| c.is_ascii_hexdigit())
        || !matches!(extension, "beeftv-plugin" | "tgz" | "zip")
        || (raw != name && !raw.ends_with(&format!("/plugin-packages/{name}")))
    {
        return Err(invalid());
    }
    Ok(name)
}

fn checked_dir(root: &Path, relative: &str) -> Result<PathBuf> {
    let dir = archive::rooted(root, relative)?;
    if !archive::regular(&dir)?.is_dir() {
        return Err(invalid());
    }
    dir.canonicalize().map_err(|_| invalid())
}

pub(super) fn package_dir(data: &Path, bundled: &Path, r: &Record) -> Result<PathBuf> {
    if r.package_dir.is_empty() {
        return Err(invalid());
    }
    let old = locator(&r.package_dir)?;
    if r.trusted() && BUNDLED.contains(&r.id.as_str()) {
        if bundled.as_os_str().is_empty() {
            return Err(invalid());
        }
        return checked_dir(bundled, &r.id);
    }
    let base = checked_dir(data, &format!("plugins/{}", r.id))?;
    if !r.package_path.is_empty() {
        blob_name(r)?;
        return checked_dir(&base, &r.package_sha256);
    }
    // Go 直接安装在 plugins/<id> 或 plugins/<id>/node_modules/[@scope/]name。
    // node_modules 仅在这一层可进入，客户端的文件解析仍然禁止访问依赖目录。
    let marker = format!("/plugins/{}", r.id);
    let (_, tail) = old.rsplit_once(&marker).ok_or_else(invalid)?;
    match tail.trim_end_matches('/') {
        "" => Ok(base),
        "/package" => checked_dir(&base, "package"),
        entry => {
            let name = entry.strip_prefix("/node_modules/").ok_or_else(invalid)?;
            if !matches!(market::npm_spec(name),Some((n,"")) if n==name) {
                return Err(invalid());
            }
            let modules = base.join("node_modules");
            if !archive::regular(&modules)?.is_dir() {
                return Err(invalid());
            }
            checked_dir(&modules, name)
        }
    }
}

fn local_path(spec: &str) -> bool {
    Path::new(spec).is_absolute()
        || spec.starts_with(['/', '\\'])
        || (spec.as_bytes().get(1) == Some(&b':')
            && matches!(spec.as_bytes().get(2), Some(b'/' | b'\\')))
}

fn validate_descriptor(r: &Record, files: &Files, npm: bool) -> Result<(Value, Vec<String>)> {
    let (mut manifest, skills) = files.descriptor(npm)?;
    if strval(&manifest["id"]) != r.id
        || strval(&manifest["version"]) != r.version()
        || !manifest["entry"].is_null()
        || !r.manifest["entry"].is_null()
    {
        return Err(invalid());
    }
    manifest["enabled"] = json!(r.enabled());
    Ok((manifest, skills))
}

fn legacy(data: &Path, bundled: &Path, r: &Record) -> Result<(Value, Vec<String>, PathBuf)> {
    let dir = package_dir(data, bundled, r)?;
    let files = if r.trusted() {
        Files::read_dir(&dir)?
    } else {
        Files::read_go(&dir)?
    };
    if files.digest() != r.package_sha256 {
        return Err(invalid());
    }
    if !r.manifest["entry"].is_null() {
        // 旧式 QuickJS 仅保留同一路径的已核验授权。迁移数据不等于授权脚本在另一台主机运行。
        if dir != Path::new(&r.package_dir) || r.source != "package" {
            return Err(invalid());
        }
        let raw = archive::json_file(files.entries.get("manifest.json").ok_or_else(invalid)?)?;
        if !raw["apiVersion"].is_null()
            || strval(&raw["id"]) != r.id
            || raw["entry"].as_str().unwrap_or("protocol.js") != strval(&r.manifest["entry"])
        {
            return Err(invalid());
        }
        return Ok((r.manifest.clone(), vec![], dir));
    }
    let (manifest, skills) =
        validate_descriptor(r, &files, files.entries.contains_key("package.json"))?;
    Ok((manifest, skills, dir))
}

pub(super) fn reconcile(data: &Path, bundled: &Path, r: &mut Record, create: bool) -> Result<()> {
    // 工作区迁移并不授予从另一台主机上的本地目录更新插件的权限。
    let local = local_path(&r.package_spec).then(|| std::mem::take(&mut r.package_spec));
    let old = locator(&r.package_dir)?;
    for saved in &r.skill_dirs {
        locator(saved.to_str().ok_or_else(invalid)?)?;
    }
    let (manifest, skills, dir) = if !r.package_path.is_empty() {
        let bytes = snapshot::blob(data, r)?;
        let npm = archive::extension(&bytes) == "tgz";
        let files = if npm {
            Files::tar(&bytes, "")?
        } else {
            Files::zip(&bytes)?
        };
        let (manifest, skills) = validate_descriptor(r, &files, npm)?;
        r.package_path = blob_name(r)?.to_owned();
        if !npm && files.entries.len() == 1 {
            if !old.is_empty() || !skills.is_empty() {
                return Err(invalid());
            }
            r.manifest = manifest;
            r.skill_dirs.clear();
            return Ok(());
        }
        let plugins = snapshot::directory(data, "plugins")?;
        let parent = snapshot::directory(&plugins, &r.id)?;
        let (dir, _) = files.materialize(&parent, &r.package_sha256, create)?;
        (manifest, skills, dir)
    } else if !old.is_empty() {
        legacy(data, bundled, r)?
    } else {
        if !r.skill_dirs.is_empty()
            || !strval(&r.manifest["client"]).is_empty()
            || !r.manifest["entry"].is_null()
            || !items(&r.manifest["contributes"]["skills"]).is_empty()
        {
            return Err(invalid());
        }
        return Ok(());
    };
    let dirs = skills
        .iter()
        .map(|rel| checked_dir(&dir, rel))
        .collect::<Result<Vec<_>>>()?;
    if dir == Path::new(&r.package_dir)
        && let Some(source) = local
    {
        r.package_spec = source;
    }
    r.package_dir = dir.to_str().ok_or_else(invalid)?.to_owned();
    r.manifest = manifest;
    r.skill_dirs = dirs;
    Ok(())
}
