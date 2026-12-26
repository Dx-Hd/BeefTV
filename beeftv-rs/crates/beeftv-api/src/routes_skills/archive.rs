//! 只读取内存中的 ZIP，不把第三方目录解压到宿主机。GitHub 归档先核对完整仓库，再截取用户指定的技能。
use super::*;
use ring::digest::{Context, Digest, SHA1_FOR_LEGACY_USE_ONLY};
use std::{
    collections::{BTreeMap, HashSet},
    io::{Cursor, Read},
};
use zip::ZipArchive;

pub(super) struct GitCheck {
    pub commit: String,
    pub tree: Option<String>,
}

fn invalid() -> AppError {
    AppError::bad_request("技能 ZIP 文件无效、路径冲突或包含链接")
}
fn mismatch() -> AppError {
    AppError::new(502, "GitHub 技能包与指定提交不符")
}

// 与 Git 仓库现有对象 ID 互操作。安装后的内容摘要仍用持久层的 SHA-256。
fn object(kind: &str, bytes: &[u8]) -> Digest {
    let mut h = Context::new(&SHA1_FOR_LEGACY_USE_ONLY);
    h.update(format!("{kind} {}\0", bytes.len()).as_bytes());
    h.update(bytes);
    h.finish()
}
#[derive(Default)]
struct Tree {
    entries: BTreeMap<String, Node>,
}
enum Node {
    Folder(Tree),
    File(bool, Digest),
}
impl Tree {
    fn push(&mut self, relative: &str, executable: bool, bytes: &[u8]) -> Result<(), AppError> {
        let mut node = self;
        let mut parts = relative.split('/');
        let filename = parts.next_back().ok_or_else(invalid)?;
        for part in parts {
            if node.entries.contains_key(part) {
                return Err(invalid());
            }
            let Node::Folder(next) = node
                .entries
                .entry(format!("{part}/"))
                .or_insert_with(|| Node::Folder(Tree::default()))
            else {
                return Err(invalid());
            };
            node = next;
        }
        if node.entries.contains_key(&format!("{filename}/"))
            || node
                .entries
                .insert(
                    filename.into(),
                    Node::File(executable, object("blob", bytes)),
                )
                .is_some()
        {
            return Err(invalid());
        }
        Ok(())
    }
    fn hash(self) -> Digest {
        let mut bytes = Vec::new();
        for (name, value) in self.entries {
            let (mode, digest) = match value {
                Node::Folder(folder) => ("40000", folder.hash()),
                Node::File(executable, digest) => {
                    (if executable { "100755" } else { "100644" }, digest)
                }
            };
            bytes.extend_from_slice(format!("{mode} {}\0", name.trim_end_matches('/')).as_bytes());
            bytes.extend_from_slice(digest.as_ref());
        }
        object("tree", &bytes)
    }
}

pub(super) fn unpack(
    raw: Vec<u8>,
    subdir: &str,
    check: Option<GitCheck>,
) -> Result<skills::Files, AppError> {
    let mut input = Cursor::new(raw);
    let declared = package::archive_count(&mut input).map_err(|_| invalid())?;
    let mut zip = ZipArchive::new(input).map_err(|_| invalid())?;
    if zip.len() != declared || zip.offset() != 0 {
        return Err(invalid());
    }
    if let Some(git) = &check
        && !zip.comment().eq_ignore_ascii_case(git.commit.as_bytes())
    {
        return Err(mismatch());
    }
    let mut root = None;
    let mut tree = Tree::default();
    let mut files = skills::Files::new();
    let mut seen = HashSet::new();
    let mut total = 0;
    for index in 0..zip.len() {
        let mut file = zip.by_index(index).map_err(|_| invalid())?;
        let directory = file.is_dir();
        let name = std::str::from_utf8(file.name_raw()).map_err(|_| invalid())?;
        let name = if directory {
            name.strip_suffix('/').ok_or_else(invalid)?
        } else {
            name
        };
        if !safe_entry(name)
            || !seen.insert(name.to_lowercase())
            || file.enclosed_name().is_none()
            || file.unix_mode().is_some_and(|m| {
                m & 0o170000 != 0 && m & 0o170000 != if directory { 0o040000 } else { 0o100000 }
            })
        {
            return Err(invalid());
        }
        let mut relative = name;
        if let Some(git) = &check {
            let (prefix, rest) = name.split_once('/').unwrap_or((name, ""));
            if !prefix
                .to_ascii_lowercase()
                .ends_with(&format!("-{}", git.commit))
                || root.get_or_insert_with(|| prefix.to_owned()) != prefix
                || (!directory && rest.is_empty())
            {
                return Err(mismatch());
            }
            relative = rest;
        }
        if directory {
            continue;
        }
        let relative = relative.to_owned();
        let mut body = Vec::new();
        if file.size() > package::MAX_PACKAGE - total {
            return Err(invalid());
        }
        (&mut file)
            .take(package::MAX_PACKAGE - total + 1)
            .read_to_end(&mut body)
            .map_err(|_| invalid())?;
        total += body.len() as u64;
        if total > package::MAX_PACKAGE || file.size() != body.len() as u64 {
            return Err(invalid());
        }
        if check.as_ref().is_some_and(|git| git.tree.is_some()) {
            tree.push(
                &relative,
                file.unix_mode().is_some_and(|m| m & 0o111 != 0),
                &body,
            )?;
        }
        if relative
            .split('/')
            .any(|s| matches!(s, "__MACOSX" | ".DS_Store" | "node_modules"))
        {
            continue;
        }
        if check.is_some() && relative.split('/').any(|s| s.starts_with('.')) {
            continue;
        }
        files.insert(relative, body);
    }
    if let Some(expected) = check.as_ref().and_then(|git| git.tree.as_deref())
        && hex::encode(tree.hash()) != expected
    {
        return Err(mismatch());
    }
    if check.is_none()
        && let Some((head, _)) = files.keys().next().and_then(|path| path.split_once('/'))
    {
        let wrapper = format!("{head}/");
        if files.keys().all(|k| k.starts_with(&wrapper)) {
            files = select(files, &wrapper)
        }
    }
    if !subdir.is_empty() {
        if !package::valid_path(subdir) {
            return Err(invalid());
        }
        let mut prefix = format!("{subdir}/");
        if !files.keys().any(|path| path.starts_with(&prefix)) && !subdir.contains('/') {
            let mut matches = Vec::new();
            for (path, body) in &files {
                if let Some(base) = skill_root(path)
                    && metadata::parse(body).is_ok_and(|m| m.technical == subdir)
                {
                    matches.push(base.to_owned())
                }
            }
            if matches.len() != 1 {
                return Err(AppError::bad_request("请指定唯一的 GitHub 技能目录"));
            }
            prefix = matches.remove(0);
            if prefix.is_empty() {
                let nested = files
                    .keys()
                    .filter_map(|path| skill_root(path))
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect::<Vec<_>>();
                files.retain(|path, _| !nested.iter().any(|root| path.starts_with(root)));
            }
        }
        files = select(files, &prefix);
    }
    if !files.contains_key("SKILL.md") {
        let roots = files
            .keys()
            .filter_map(|s| skill_root(s))
            .map(str::to_owned)
            .collect::<Vec<_>>();
        match roots.as_slice() {
            [] => return Err(AppError::bad_request("技能包缺少 SKILL.md")),
            [prefix] => files = select(files, prefix),
            _ => {
                return Err(AppError::bad_request(
                    "技能包包含多个 SKILL.md，请指定单个技能目录",
                ));
            }
        }
    }
    if files.keys().any(|s| !package::valid_path(s)) {
        return Err(invalid());
    }
    Ok(files)
}
fn safe_entry(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 1024
        && !name.contains(['\\', ':'])
        && !name.chars().any(char::is_control)
        && name.split('/').count() <= 64
        && name
            .split('/')
            .all(|s| !matches!(s, "" | "." | "..") && !s.eq_ignore_ascii_case(".git"))
}
fn skill_root(path: &str) -> Option<&str> {
    path.strip_suffix("SKILL.md")
        .filter(|root| root.is_empty() || root.ends_with('/'))
}
fn select(files: skills::Files, prefix: &str) -> skills::Files {
    files
        .into_iter()
        .filter_map(|(k, v)| k.strip_prefix(prefix).map(|p| (p.to_owned(), v)))
        .collect()
}
