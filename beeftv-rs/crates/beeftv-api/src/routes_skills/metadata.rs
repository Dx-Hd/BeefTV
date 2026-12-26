//! 原文原样入包。这里的解析仅用于名称、简介和版本显示，不执行 YAML 标签。
use beeftv_core::AppError;
use serde::Deserialize;

#[derive(Default, Deserialize)]
#[serde(default)]
struct Extra {
    version: String,
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct Front {
    name: String,
    description: String,
    version: String,
    metadata: Extra,
}

#[derive(Default)]
pub(super) struct Metadata {
    pub name: String,
    pub technical: String,
    pub description: String,
    pub version: String,
}

fn fit(raw: &str, limit: usize) -> String {
    let raw = raw.trim();
    if raw.chars().count() <= limit {
        raw.into()
    } else {
        format!(
            "{}…",
            raw.chars().take(limit - 1).collect::<String>().trim_end()
        )
    }
}

fn fallback(lines: &[&str]) -> Front {
    let mut front = Front::default();
    let mut nested = false;
    for &line in lines {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim().trim_matches(['\'', '"']);
        if key.starts_with(char::is_whitespace) {
            if nested && key.trim() == "version" && front.version.is_empty() {
                front.metadata.version = value.into();
            }
            continue;
        }
        nested = key.trim() == "metadata";
        match key.trim() {
            "name" => front.name = value.into(),
            "description" => front.description = value.into(),
            "version" => front.version = value.into(),
            _ => {}
        }
    }
    front
}

pub(super) fn parse(bytes: &[u8]) -> Result<Metadata, AppError> {
    let invalid = || AppError::bad_request("入口 SKILL.md 必须是非空 UTF-8 文本");
    let text = std::str::from_utf8(bytes)
        .map_err(|_| invalid())?
        .trim_start_matches('\u{feff}');
    if text.trim().is_empty() || text.contains('\0') {
        return Err(invalid());
    }
    let mut lines = text.lines();
    let mut front = Front::default();
    if lines.clone().next().is_some_and(|s| s.trim() == "---") {
        lines.next();
        let mut block = Vec::new();
        let mut total = 0;
        for line in &mut lines {
            if line.trim() == "---" {
                front =
                    serde_yaml_ng::from_str(&block.join("\n")).unwrap_or_else(|_| fallback(&block));
                break;
            }
            total += line.len() + 1;
            if total > 64 * 1024 {
                return Err(AppError::bad_request("技能元数据长度超过 64KB"));
            }
            block.push(line);
        }
    }
    let mut title = String::new();
    let mut paragraph = Vec::new();
    let mut done = !front.description.trim().is_empty();
    let mut fence = None;
    for line in lines {
        if !title.is_empty() && done {
            break;
        }
        let trim = line.trim();
        if trim.starts_with("~~~") || trim.starts_with("\x60\x60\x60") {
            let mark = trim.as_bytes()[0];
            let run = trim.bytes().take_while(|b| *b == mark).count();
            match fence {
                None => fence = Some((mark, run)),
                Some((ch, n)) if ch == mark && run >= n && run == trim.len() => fence = None,
                _ => {}
            }
            continue;
        }
        if fence.is_some() {
            continue;
        }
        if trim.starts_with('#') {
            if title.is_empty()
                && !line.starts_with("    ")
                && !line.starts_with('\t')
                && let Some(h) = trim.strip_prefix("# ")
            {
                let clipped = h.trim_end_matches('#');
                title = if clipped.ends_with(' ') { clipped } else { h }
                    .trim()
                    .into()
            }
        } else if !done {
            if trim.is_empty() {
                done = !paragraph.is_empty()
            } else {
                paragraph.push(trim);
                done = paragraph.len() >= 1024 || trim.len() > 4096;
            }
        }
    }
    let technical = front.name.trim();
    let friendly = technical
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
        && title
            .chars()
            .any(|ch| ('\u{3400}'..='\u{9fff}').contains(&ch))
        && title.chars().count() <= 80;
    let name = if technical.is_empty() || friendly {
        &title
    } else {
        technical
    };
    let description = if front.description.trim().is_empty() {
        paragraph.join(" ")
    } else {
        front.description
    };
    let version = if front.version.trim().is_empty() {
        front.metadata.version
    } else {
        front.version
    };
    Ok(Metadata {
        name: fit(name, 80),
        technical: technical.into(),
        description: fit(&description, 1024),
        version: version.trim().chars().take(64).collect(),
    })
}
