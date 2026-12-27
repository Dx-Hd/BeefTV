//! Only files linked by an authorized SKILL.md are eligible. Compare a
//! fresh, validated package against the selection that was priced.
use super::*;
use crate::repo_skill_context::{
    Pin,
    package::{self, Capture, File},
};
use regex::Regex;
use serde_json::{Value, json};
use std::{collections::BTreeSet, path::Path, sync::LazyLock};

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SkillProof {
    pub skill_id: String,
    version_id: String,
    content_hash: String,
    files: Vec<String>,
    seal: String,
}

pub(super) fn permitted_release(raw: &str) -> bool {
    if raw.trim().is_empty() {
        return true;
    }
    let Ok(meta) = serde_json::from_str::<Value>(raw) else {
        return false;
    };
    meta.is_object()
        && match meta.get("requirements") {
            None | Some(Value::Null) => true,
            Some(Value::Array(items)) => items.iter().all(|v| v == "beeftv.canvas"),
            _ => false,
        }
}

pub(super) fn mentioned(prompt: &str, name: &str) -> bool {
    !name.is_empty()
        && ["@", "/"].into_iter().any(|prefix| {
            let token = format!("{prefix}{name}");
            prompt.match_indices(&token).any(|(index, _)| {
                prompt[index + token.len()..]
                    .chars()
                    .next()
                    .is_none_or(|c| c.is_whitespace() || ",.!?;:，。！？；：、)]}】）".contains(c))
            })
        })
}

fn terms(raw: &str) -> BTreeSet<String> {
    static TOKEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[a-z0-9_-]{2,}").unwrap());
    static HAN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\p{Han}").unwrap());
    let lower = raw.to_lowercase();
    let mut result = TOKEN
        .find_iter(&lower)
        .map(|v| v.as_str().to_owned())
        .collect::<BTreeSet<_>>();
    let mut previous = None;
    for c in HAN.find_iter(&lower) {
        if let Some(before) = previous {
            result.insert(format!("{before}{}", c.as_str()));
        }
        previous = Some(c.as_str());
    }
    result
}

fn link(entry: &str, f: &File) -> Option<usize> {
    let path = f.path.to_ascii_lowercase();
    let ext = path.rsplit_once('.')?.1;
    if path == "skill.md"
        || path.starts_with("scripts/")
        || path.starts_with("script/")
        || path.starts_with("assets/")
        || matches!(f.kind.as_str(), "image" | "video" | "audio" | "binary")
        || !matches!(
            ext,
            "md" | "mdx" | "txt" | "json" | "yaml" | "yml" | "toml" | "csv"
        )
    {
        return None;
    }
    entry.find(&f.path)
}

fn linked(entry: &str, files: &[File], prompt: &str) -> Vec<String> {
    static REQUIRED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"(先|必须|需要|完成[^。；]*前)[^。；]{0,24}(读取|阅读)|(读取|阅读)[^。；]{0,24}(先|必须)"
    ).unwrap()
    });
    let wanted = terms(prompt);
    let mut candidates = vec![];
    for f in files {
        let Some(i) = link(entry, f) else { continue };
        let start = entry[..i].rfind('\n').map_or(0, |i| i + 1);
        let end = entry[i..]
            .find('\n')
            .map_or(entry.len(), |offset| i + offset);
        let label = format!("{} {}", f.path, &entry[start..end]);
        let required = REQUIRED.is_match(&label);
        let score = terms(&label)
            .intersection(&wanted)
            .map(|v| v.chars().count())
            .sum::<usize>();
        if required || score > 0 {
            candidates.push((!required, std::cmp::Reverse(score), i, f.path.as_str()));
        }
    }
    candidates.sort();
    candidates
        .into_iter()
        .take(3)
        .map(|v| v.3.to_owned())
        .collect()
}

const TRUNCATED: &str = "\n\n（文件内容超过本轮技能上下文预算，已在此处截断。）";
fn bounded(text: &str, remaining: &mut usize) -> String {
    let size = text.encode_utf16().count();
    if size <= *remaining {
        *remaining -= size;
        return text.into();
    }
    let mut left = remaining.saturating_sub(TRUNCATED.encode_utf16().count());
    *remaining = 0;
    let mut result = String::new();
    for c in text.chars() {
        if c.len_utf16() > left {
            break;
        }
        left -= c.len_utf16();
        result.push(c);
    }
    result.push_str(TRUNCATED);
    result
}

fn part(name: &str, body: &str) -> String {
    format!(
        "<skill-file path=\"{}\">\n{body}\n</skill-file>",
        html_escape::encode_quoted_attribute(name)
    )
}

#[derive(sqlx::FromRow, Serialize)]
struct Authority {
    grant_id: String,
    revision: i64,
    role: String,
    member_updated: String,
    skill_updated: String,
    current_version: String,
    release: String,
}

pub(super) enum Selection<'a> {
    Prompt(&'a str),
    Pinned(&'a SkillProof),
}

pub(super) async fn render(
    conn: &mut SqliteConnection,
    dir: &Path,
    team: &str,
    member: &str,
    skill: &Skill,
    mut budget: usize,
    selection: Selection<'_>,
) -> Result<(String, SkillProof), DbError> {
    let authority=sqlx::query_as::<_,Authority>(
        "SELECT g.id grant_id,g.revision,m.role,coalesce(CAST(m.updated_at AS TEXT),'') member_updated,
         coalesce(CAST(s.updated_at AS TEXT),'') skill_updated,coalesce(s.current_version_id,'') current_version,
         coalesce(v.market_release_json,'') AS release FROM team_skill_grants g
         JOIN dxtv_team_members m ON m.id=g.member_id AND m.team_id=g.team_id
         JOIN skills s ON s.id=g.skill_id AND s.status=1
         LEFT JOIN skill_versions v ON v.id=s.current_version_id AND v.skill_id=s.id
         WHERE g.active=1 AND g.team_id=? AND g.member_id=? AND g.skill_id=? AND g.version_id=?
         AND g.content_hash=? AND g.revision=?"
    ).bind(team).bind(member).bind(&skill.skill_id).bind(&skill.version_id)
        .bind(&skill.content_hash).bind(skill.revision).fetch_optional(&mut *conn).await?.ok_or_else(changed)?;
    if !permitted_release(&authority.release) {
        return Err(changed());
    }
    let pin = Pin {
        skill_id: skill.skill_id.clone(),
        version_id: skill.version_id.clone(),
        content_hash: skill.content_hash.clone(),
        ..Default::default()
    };
    let ordered = match selection {
        Selection::Prompt(_) if authority.current_version.is_empty() => vec![],
        Selection::Prompt(prompt) => {
            let files = package::manifest_in(conn, &pin.version_id)
                .await
                .map_err(|_| changed())?;
            linked(&skill.instruction, &files, prompt)
        }
        Selection::Pinned(proof) => proof.files.clone(),
    };
    if ordered.len() > 3 {
        return Err(changed());
    }
    let (entry, files, version, contents) = if authority.current_version.is_empty() {
        (
            skill.instruction.clone(),
            Vec::new(),
            skill.version.clone(),
            std::collections::BTreeMap::new(),
        )
    } else {
        // Validate every entry against the current pin in one pass, keeping only
        // the selected references and SKILL.md, never unrelated package bytes.
        let pkg = package::library(conn, dir, &pin, Capture::TextFiles(ordered.clone()))
            .await
            .map_err(|_| changed())?;
        if !safe_instruction(&pkg.entry) || pkg.entry.trim() != skill.instruction.trim() {
            return Err(changed());
        }
        (pkg.entry, pkg.files, pkg.pin.version, pkg.contents)
    };
    let mut selected = Vec::new();
    let mut digests = vec![hash(&entry)];
    let mut parts = vec![part("SKILL.md", &bounded(&entry, &mut budget))];
    for name in ordered {
        let file = files
            .iter()
            .find(|item| item.path == name && link(&entry, item).is_some())
            .ok_or_else(changed)?;
        let raw =
            std::str::from_utf8(contents.get(&name).ok_or_else(changed)?).map_err(|_| changed())?;
        if raw.contains('\0') {
            return Err(changed());
        }
        if budget == 0
            || (raw.encode_utf16().count() > budget && budget <= TRUNCATED.encode_utf16().count())
        {
            return Err(DbError::Invalid(
                "技能正文和必读参考文档超过上下文预算，请精简后重新报价".into(),
            ));
        }
        let body = bounded(raw, &mut budget);
        if body.is_empty() {
            continue;
        }
        parts.push(part(&name, &body));
        selected.push(name);
        digests.push(file.sha256.clone());
    }
    let escaped = html_escape::encode_quoted_attribute;
    let text = format!(
        "<skill-context skill-id=\"{}\" name=\"{}\" version=\"{}\">\n{}\n</skill-context>",
        escaped(&skill.skill_id),
        escaped(&skill.name),
        escaped(&version),
        parts.join("\n\n")
    );
    let seal = hash(
        &json!([
            team,
            member,
            authority,
            pin.identity(),
            skill.name,
            version,
            selected,
            digests,
            hash(&text)
        ])
        .to_string(),
    );
    Ok((
        text,
        SkillProof {
            skill_id: pin.skill_id,
            version_id: pin.version_id,
            content_hash: pin.content_hash,
            files: selected,
            seal,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn required_documents_outrank_relevant_files_and_exclude_scripts() {
        let names = [
            "docs/intro.md",
            "references/镜头.txt",
            "references/motion.json",
            "scripts/secret.md",
            "docs/last.md",
            "unused.txt",
            "assets/cover.md",
        ];
        let items = names.map(|path| File {
            path: path.into(),
            mime_type: "text/plain".into(),
            kind: "markdown".into(),
            size: 1,
            sha256: String::new(),
        });
        let body = "运动提示 docs/intro.md\n镜头 references/镜头.txt\nmotion references/motion.json\n必须读取 scripts/secret.md\n必须读取 docs/last.md\n需要阅读 assets/cover.md";
        assert_eq!(
            linked(body, &items, "镜头 motion 运动"),
            vec!["docs/last.md", "references/motion.json", "docs/intro.md"]
        );
        assert!(mentioned("请用 /画面，输出", "画面"));
        assert!(!mentioned("请用 /画面甲", "画面"));
    }
    #[test]
    fn budget_counts_utf16_and_does_not_break_surrogate_pairs() {
        let mut budget = 64;
        let text = bounded(&"🐝".repeat(64), &mut budget);
        assert!(text.encode_utf16().count() <= 64);
        assert!(text.contains("截断"));
        assert_eq!(budget, 0);
    }
}
