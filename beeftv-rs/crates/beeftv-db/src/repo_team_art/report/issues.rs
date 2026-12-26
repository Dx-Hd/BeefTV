use super::*;

fn topic(v: &Value) -> Option<u8> {
    let text = format!("{} {} {}", v["title"], v["explanation"], v["targetDescription"]).to_lowercase();
    let has = |words: &[&str]| words.iter().any(|word| text.contains(word));
    let subject = has(&[
        "主体", "人物", "女性", "脸", "面部", "人像", "subject", "person", "face",
    ]);
    let focus = has(&[
        "焦点",
        "动线",
        "注意力",
        "视觉阅读",
        "视觉重量",
        "压过",
        "抢走",
        "focus",
        "attention",
    ]);
    if subject
        && has(&[
            "受光",
            "暗部",
            "阴影",
            "亮度",
            "曝光",
            "轮廓光",
            "分离",
            "融入背景",
            "冷影",
            "lighting",
            "shadow",
        ])
    {
        Some(0)
    } else if focus && has(&["前景", "近景", "背影", "foreground"]) {
        Some(1)
    } else if focus
        && has(&[
            "高饱和",
            "饱和度",
            "亮点",
            "光点",
            "霓虹",
            "色彩焦点",
            "saturation",
            "highlight",
            "hotspot",
        ])
    {
        Some(2)
    } else if subject
        && has(&[
            "留白",
            "拥挤",
            "切线",
            "裁切",
            "边缘",
            "间距",
            "轮廓贴近",
            "negative space",
            "crop",
        ])
    {
        Some(3)
    } else {
        None
    }
}

fn drafts(rows: &[Value], is_issue: bool, candidates: &[Value]) -> Result<Vec<Value>> {
    let mut ids = HashSet::new();
    let mut topics = HashSet::new();
    let mut sources = HashSet::new();
    let mut ranked = Vec::new();
    for row in rows {
        fields(
            row,
            if is_issue {
                "id category title explanation confidence suggestion sourceCandidateIds severity targetDescription"
            } else {
                "id category title explanation confidence suggestion sourceCandidateIds"
            },
        )?;
        required(ids.insert(clean(&row["id"], 80, false)?))?;
        clean(&row["title"], 180, false)?;
        clean(&row["explanation"], 1000, false)?;
        let mut score = number(&row["confidence"], 0.68)?;
        let mut v = row.clone();
        if is_issue {
            clean(&row["targetDescription"], 300, false)?;
            let weight = match row["severity"].as_str() {
                Some("high") => 3.,
                Some("medium") => 2.,
                Some("low") => 1.,
                _ => return Err(Error::Review),
            };
            score = weight * 0.7 + score * 0.3;
            if let Some(key) = topic(row) {
                required(topics.insert((row["category"].as_str(), key)))?;
            }
            v["target"] = json!({"type":"global","points":[]});
            v["targetSource"] = json!("global");
        }
        let s = &row["suggestion"];
        fields(s, "goal actions preserve expectedEffect")?;
        clean(&s["goal"], 500, true)?;
        clean(&s["expectedEffect"], 500, true)?;
        for key in ["actions", "preserve"] {
            strings(&s[key], 6, 500)?;
        }
        let refs = list(&row["sourceCandidateIds"], 8)?;
        required(!refs.is_empty())?;
        let kind = if is_issue { "issue" } else { "option" };
        for id in refs {
            required(
                (!is_issue || sources.insert(id.as_str().ok_or(Error::Review)?))
                    && candidates.iter().any(|c| {
                        c["id"] == *id && c["kind"] == kind && c["category"] == row["category"]
                    }),
            )?;
        }
        ranked.push((score, v));
    }
    ranked.sort_by(|a, b| b.0.total_cmp(&a.0));
    Ok(ranked.into_iter().map(|(_, v)| v).collect())
}

pub(super) fn aggregate(data: &Value, candidates: &[Value]) -> Result<(Vec<Value>, Vec<Value>)> {
    fields(data, "summary strengths issues options")?;
    clean(&data["summary"], 1600, false)?;
    strings(&data["strengths"], 8, 500)?;
    Ok((
        drafts(list(&data["issues"], 5)?, true, candidates)?,
        drafts(list(&data["options"], 4)?, false, candidates)?,
    ))
}

fn lookup<'a>(rows: &'a Value, item: &Value, n: usize) -> Result<&'a Value> {
    let entries = list(rows, n)?;
    required(entries.len() == n)?;
    entries
        .iter()
        .find(|row| row["issueId"] == item["id"])
        .ok_or(Error::Review)
}

fn target(v: &Value) -> Result<&'static str> {
    fields(v, "type points")?;
    let points = list(&v["points"], 12)?
        .iter()
        .map(|p| {
            fields(p, "x y")?;
            Ok((number(&p["x"], 0.)?, number(&p["y"], 0.)?))
        })
        .collect::<Result<Vec<_>>>()?;
    match v["type"].as_str() {
        Some("global") if points.is_empty() => return Ok("global"),
        Some("point" | "points") if !points.is_empty() => (),
        Some("box") if points.len() >= 2 => {
            required(
                (points[0].0 - points[1].0).abs() >= 0.025 && (points[0].1 - points[1].1).abs() >= 0.025,
            )?;
        }
        Some("polygon") if points.len() >= 3 => {
            let area = points
                .iter()
                .zip(points.iter().cycle().skip(1))
                .map(|(a, b)| a.0 * b.1 - b.0 * a.1)
                .sum::<f64>()
                .abs()
                / 2.;
            required(area >= 0.025 * 0.025)?;
        }
        _ => return Err(Error::Review),
    }
    Ok("model")
}

pub(super) fn ground(items: &mut [Value], data: &Value) -> Result<()> {
    let count = items.len();
    for item in items {
        let row = lookup(&data["targets"], item, count)?;
        let source = target(&row["target"])?;
        number(
            &row["groundingConfidence"],
            if source == "model" { 0.65 } else { 0. },
        )?;
        item["target"] = row["target"].clone();
        item["targetSource"] = json!(source);
        item["groundingConfidence"] = row["groundingConfidence"].clone();
    }
    Ok(())
}

pub(super) fn decisions(items: &mut [Value], data: &Value, edits: &Value) -> Result<Value> {
    let mut confirmed = 0;
    let checked = items.len();
    for item in items {
        let v = lookup(&data["decisions"], item, checked)?;
        match v["verdict"].as_str() {
            Some("confirmed") => confirmed += 1,
            Some("uncertain") => (),
            _ => return Err(Error::Review),
        }
        number(&v["confidence"], 0.)?;
        clean(&v["reason"], 500, false)?;
        item["verification"] =
            json!({"verdict":v["verdict"],"confidence":v["confidence"],"reason":v["reason"]});
        let p = lookup(&edits["prompts"], item, checked)?;
        item["editPrompt"] = json!(clean(&p["editPrompt"], 2400, false)?);
    }
    Ok(json!({"checked":checked,"confirmed":confirmed,"uncertain":checked-confirmed,"rejected":0}))
}
