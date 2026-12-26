use super::*;
use archive::{Files, MAX_PACKAGE};
use base64::{Engine, engine::general_purpose::STANDARD};
use install::Source;
use sha2::{Digest, Sha256, Sha512};
use std::path::Path as P;

fn mismatch() -> AppError {
    err(
        409,
        "plugin_integrity_failed",
        "插件版本或下载包摘要与来源不一致",
    )
}
fn verify(bytes: &[u8], digest: &str) -> Result<()> {
    if digest.len() != 64 || !archive::hash(bytes).eq_ignore_ascii_case(digest) {
        return Err(mismatch());
    }
    Ok(())
}

fn check_sri(data: &[u8], dist: &Value) -> Result<()> {
    let mut supported = false;
    for value in strval(&dist["integrity"]).split_ascii_whitespace() {
        if let Some(raw) = value.strip_prefix("sha512-") {
            supported = true;
            if raw == STANDARD.encode(Sha512::digest(data)) {
                return Ok(());
            }
        } else if let Some(raw) = value.strip_prefix("sha256-") {
            supported = true;
            if raw == STANDARD.encode(Sha256::digest(data)) {
                return Ok(());
            }
        }
    }
    if !supported && !strval(&dist["sha256"]).is_empty() {
        return verify(data, strval(&dist["sha256"]));
    }
    if !supported && strval(&dist["shasum"]).len() == 40 {
        let digest = ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, data);
        if hex::encode(digest.as_ref()).eq_ignore_ascii_case(strval(&dist["shasum"])) {
            return Ok(());
        }
    }
    Err(mismatch())
}

fn github(spec: &str) -> Result<(String, &str)> {
    let (repo, path) = spec.split_once("#path:").unwrap_or((spec, ""));
    let (repo, git_ref) = repo.split_once('@').unwrap_or((repo, "main"));
    let (owner, name) = repo.split_once('/').ok_or_else(source_invalid)?;
    for part in [owner, name, git_ref] {
        if part.is_empty()
            || part.contains("..")
            || !part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        {
            return Err(source_invalid());
        }
    }
    Ok((
        format!("https://codeload.github.com/{owner}/{name}/tar.gz/{git_ref}"),
        path.trim_matches('/'),
    ))
}

impl SourceRegistry {
    pub(in super::super) async fn download(&self, s: &AppState, source: &str) -> Result<Source> {
        let spec = source
            .trim()
            .strip_prefix("npm:")
            .unwrap_or(source.trim())
            .trim();
        if spec.is_empty() || spec.len() > 1024 || spec.chars().any(char::is_control) {
            return Err(source_invalid());
        }
        if BUNDLED.contains(&spec) {
            return Err(reserved());
        }
        let target = P::new(spec);
        if target.is_absolute() {
            if s.security.require_auth {
                return Err(AppError::forbidden("云端安装请上传插件包"));
            }
            if target.is_symlink() {
                return Err(source_invalid());
            }
            let (files, bytes) = if target.is_dir() {
                if !target.join("package.json").is_file() {
                    return Err(invalid());
                }
                let files = Files::read_dir(target)?;
                let bytes = files.pack()?;
                (files, bytes)
            } else {
                let data = archive::read(
                    target.parent().ok_or_else(invalid)?,
                    file_name(spec),
                    MAX_PACKAGE,
                )?;
                (Files::tar(&data, "")?, data)
            };
            return Ok(Source::from_npm(
                files,
                bytes,
                spec.to_owned(),
                String::new(),
                String::new(),
            ));
        }
        if spec.starts_with("github:")
            || spec.starts_with("https://")
            || spec.starts_with("http://")
        {
            let (url, digest) = spec.split_once("#sha256=").unwrap_or((spec, ""));
            let (raw, sub) = if let Some(repo) = url.strip_prefix("github:") {
                github(repo)?
            } else {
                (url.to_string(), "")
            };
            if raw.contains('?') || raw.contains('#') {
                return Err(source_invalid());
            }
            let bytes = self.bytes(&raw, MAX_PACKAGE, 90).await?;
            if !digest.is_empty() || spec.contains("#sha256=") {
                verify(&bytes, digest)?;
            }
            let files = Files::tar(&bytes, sub)?;
            let bytes = if sub.is_empty() { bytes } else { files.pack()? };
            return Ok(Source::from_npm(
                files,
                bytes,
                spec.to_string(),
                String::new(),
                String::new(),
            ));
        }
        let (name, tag) = npm_spec(spec).ok_or_else(source_invalid)?;
        let curated = self.curated(s, false).await?;
        let (bytes, version) = if let Some(entry) = lookup(&curated, name).filter(|p| {
            !strval(&p["tarball"]).is_empty() || !strval(&p["mirrorTarball"]).is_empty()
        }) {
            let pinned = strval(&entry["version"]);
            if pinned.is_empty() || (!matches!(tag, "" | "latest") && tag != pinned) {
                return Err(mismatch());
            }
            let digest = strval(&entry["sha256"]);
            if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(mismatch());
            }
            let mut addresses = [strval(&entry["tarball"]), strval(&entry["mirrorTarball"])];
            if self.base == remote::MIRROR {
                addresses.reverse();
            }
            let mut content = None;
            for target in addresses.into_iter().filter(|v| !v.is_empty()) {
                if let Ok(data) = self.bytes(target, MAX_PACKAGE, 65).await {
                    verify(&data, digest)?;
                    content = Some(data);
                    break;
                }
            }
            (content.ok_or_else(unavailable)?, pinned.to_owned())
        } else {
            let meta = self.npm(name, tag).await?;
            let version = strval(&meta["version"]);
            if strval(&meta["name"]) != name
                || version.is_empty()
                || (version_core(tag).is_some() && version != tag)
            {
                return Err(mismatch());
            }
            let target = strval(&meta["dist"]["tarball"]);
            let data = self.bytes(target, MAX_PACKAGE, 90).await?;
            check_sri(&data, &meta["dist"])?;
            (data, version.to_owned())
        };
        let (files, bytes) =
            tokio::task::spawn_blocking(move || Files::tar(&bytes, "").map(|files| (files, bytes)))
                .await
                .map_err(AppError::internal)??;
        Ok(Source::from_npm(
            files,
            bytes,
            spec.to_owned(),
            name.to_owned(),
            version,
        ))
    }
}
