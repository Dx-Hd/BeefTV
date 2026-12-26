//! Rebuild the client-visible report and each prompt from settled receipts.
//! No browser-provided label, issue, target or edit prompt is trusted as evidence.
use super::*;
use std::collections::HashSet;
mod issues;

const FIRST: &str = "请理解这张图片的场景上下文，不要寻找缺陷。图片名称：";
const EMPTY: &str = r#"{"imageType":"other","style":[],"subjects":[],"intendedFocus":"未确定","compositionType":[],"lightingType":[],"mood":"未确定","estimatedIntent":"未确定","sceneDepth":"medium"}"#;

fn required(condition: bool) -> Result<()> {
    condition.then_some(()).ok_or(Error::Review)
}
fn fields(v: &Value, names: &str) -> Result<()> {
    required(v.as_object().is_some_and(|o| {
        o.len() == names.split_ascii_whitespace().count()
            && names.split_ascii_whitespace().all(|k| o.contains_key(k))
    }))
}
fn clean(v: &Value, limit: usize, empty: bool) -> Result<&str> {
    v.as_str()
        .filter(|v| (empty || !v.is_empty()) && v.trim() == *v && v.encode_utf16().count() <= limit)
        .ok_or(Error::Review)
}
fn trimmed(v: &Value, limit: usize) -> Result<&str> {
    v.as_str()
        .map(str::trim)
        .filter(|s| s.encode_utf16().count() <= limit)
        .ok_or(Error::Review)
}
fn list(v: &Value, limit: usize) -> Result<&[Value]> {
    v.as_array()
        .map(Vec::as_slice)
        .filter(|v| v.len() <= limit)
        .ok_or(Error::Review)
}
fn number(v: &Value, min: f64) -> Result<f64> {
    v.as_f64().filter(|x| (min..=1.).contains(x)).ok_or(Error::Review)
}
fn strings(v: &Value, count: usize, limit: usize) -> Result<()> {
    for value in list(v, count)? {
        clean(value, limit, false)?;
    }
    Ok(())
}

fn scene(payload: &Value) -> Result<&Value> {
    let v = &payload["scene"];
    fields(
        v,
        "imageType style subjects intendedFocus compositionType lightingType mood estimatedIntent sceneDepth",
    )?;
    required(
        matches!(
            v["imageType"].as_str(),
            Some(
                "portrait"
                    | "landscape"
                    | "product"
                    | "illustration"
                    | "concept-art"
                    | "architecture"
                    | "still-life"
                    | "other"
            )
        ) && matches!(
            v["sceneDepth"].as_str(),
            Some("flat" | "shallow" | "medium" | "deep")
        ),
    )?;
    for key in ["style", "compositionType", "lightingType"] {
        strings(&v[key], 8, 100)?;
    }
    for key in ["intendedFocus", "mood", "estimatedIntent"] {
        clean(&v[key], if key == "mood" { 180 } else { 300 }, true)?;
    }
    for s in list(&v["subjects"], 8)? {
        fields(s, "id description importance")?;
        clean(&s["id"], 80, true)?;
        clean(&s["description"], 240, true)?;
        required(matches!(
            s["importance"].as_str(),
            Some("primary" | "secondary" | "background")
        ))?;
    }
    Ok(v)
}

fn category(check: &str) -> &str {
    match check {
        "subject-placement"
        | "visual-balance"
        | "negative-space"
        | "visual-flow"
        | "composition-pattern"
        | "crop-and-depth" => "composition",
        "palette" | "temperature" | "value-and-saturation" | "color-separation" => "color",
        "light-direction" | "exposure" | "volume" | "subject-separation" => "lighting",
        "human-proportion" | "object-scale" | "perspective" | "detail-consistency" => "proportion",
        _ => "",
    }
}

fn unique(used: &mut HashSet<String>, base: &str) -> String {
    let mut id = base.to_owned();
    let mut n = 2;
    while !used.insert(id.clone()) {
        id = format!("{base}-{n}");
        n += 1;
    }
    id
}

fn candidates(outputs: &[Value], scene: &Value) -> Result<Vec<Value>> {
    let mut items = Vec::new();
    let mut used = HashSet::new();
    let reviewers = ["composition", "color", "lighting", "structure"];
    for (review, output) in reviewers.iter().zip(&outputs[1..5]) {
        let proposals = output["candidates"].as_array().ok_or(Error::Review)?;
        let mut local = HashSet::new();
        for (i, row) in proposals.iter().take(8).enumerate() {
            let cat = row["category"].as_str().ok_or(Error::Review)?;
            required(matches!(
                cat,
                "composition" | "color" | "lighting" | "proportion" | "other"
            ))?;
            let check = row["checkId"].as_str().unwrap_or_default().trim();
            required(check.encode_utf16().count() <= 80)?;
            let kind = if row["kind"] == "option" {
                "option"
            } else {
                "issue"
            };
            let severity = row["severity"].as_f64().ok_or(Error::Review)?.clamp(0., 1.);
            let confidence = row["confidence"].as_f64().ok_or(Error::Review)?.clamp(0., 1.);
            let title = trimmed(&row["title"], 180)?;
            let observation = trimmed(&row["observation"], 600)?;
            let reason = trimmed(&row["reason"], 800)?;
            let target = trimmed(&row["targetDescription"], 300)?;
            let mut evidence = Vec::new();
            for v in row["evidence"].as_array().into_iter().flatten().take(4) {
                if v.as_str().is_some_and(|s| !s.trim().is_empty()) {
                    evidence.push(trimmed(v, 300)?);
                }
            }
            if category(check) != cat
                || cat
                    != if *review == "structure" {
                        "proportion"
                    } else {
                        review
                    }
                || [title, observation, reason, target].contains(&"")
                || evidence.is_empty()
                || confidence < if check == "human-proportion" { 0.7 } else { 0.68 }
            {
                continue;
            }
            let mut base = row["id"].as_str().unwrap_or_default().trim().to_owned();
            if base.is_empty() {
                base = format!("candidate-{}", i + 1);
            }
            required(base.encode_utf16().count() <= 80)?;
            let local_id = unique(&mut local, &base);
            if check == "human-proportion" && scene["imageType"] != "portrait" {
                continue;
            }
            let id = unique(&mut used, &local_id);
            items.push(
                json!({"id":id,"checkId":check,"kind":kind,"category":cat,"title":title,
                "observation":observation,"reason":reason,"evidence":evidence,"severity":severity,
                "confidence":confidence,"targetDescription":target,"reviewer":review}),
            );
        }
    }
    Ok(items)
}

// JavaScript writes a whole-valued floating point number without a decimal.
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(a), Value::Number(b)) => a.as_f64() == b.as_f64(),
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len() && a.iter().all(|(k, v)| b.get(k).is_some_and(|x| same(v, x)))
        }
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| same(x, y))
        }
        _ => a == b,
    }
}

pub(super) fn original_title(request: &Request) -> Result<&str> {
    request
        .text
        .strip_prefix(FIRST)
        .filter(|s| !s.is_empty())
        .ok_or(Error::Review)
}

pub(super) fn prompt(request: &Request, title: &str, outputs: &[Value]) -> Result<()> {
    let index = request.index()?;
    if index == 0 {
        return if request.text == format!("{FIRST}{title}") {
            Ok(())
        } else {
            Err(Error::Invalid)
        };
    }
    if index < 5 {
        return if request.text
            == format!(
                "请只检查你负责的维度。图片名称：{title}\n\n场景上下文（只作为参考，不要盲从）：\n\n{EMPTY}"
            ) {
            Ok(())
        } else {
            Err(Error::Invalid)
        };
    }
    required(outputs.len() == index)?;
    let scene = scene(&outputs[0])?;
    let candidates = candidates(outputs, scene)?;
    required(!candidates.is_empty())?;
    let (verb, marker) = match index {
        5 => ("请聚合这张图片的批改结果。图片名称：", "Reviewer 候选："),
        6 => (
            "请定位这张图片中的已有批改问题。图片名称：",
            "已有问题（只能处理这些）：",
        ),
        7 => ("请复核这张图片的批改结果。图片名称：", "待复核问题："),
        8 => (
            "请为以下已定位的批改问题生成局部编辑提示词。图片名称：",
            "问题与已定位区域（只能处理这些问题）：",
        ),
        _ => return Err(Error::Review),
    };
    let (raw_scene, raw_context) = request
        .text
        .strip_prefix(&format!("{verb}{title}\n\n场景上下文：\n\n"))
        .and_then(|s| s.split_once(&format!("\n\n{marker}\n\n")))
        .ok_or(Error::Review)?;
    let decode = |text: &str| serde_json::from_str::<Value>(text).map_err(|_| Error::Review);
    required(same(&decode(raw_scene)?, scene))?;
    let expected = if index == 5 {
        candidates
    } else {
        let mut items = issues::aggregate(&outputs[5], &candidates)?.0;
        required(!items.is_empty())?;
        if index >= 7 {
            issues::ground(&mut items, &outputs[6])?;
        }
        items
    };
    required(same(&decode(raw_context)?, &Value::Array(expected)))
}

pub(super) fn verify(run: &Run, outputs: &[Value], state: &Value) -> Result<()> {
    required(matches!(outputs.len(), 5 | 6 | 9))?;
    fields(
        state,
        "schemaVersion status sourceNodeId sourceFingerprint lastRunId lastRunModel analysisStage report updatedAt",
    )?;
    let report = &state["report"];
    let valid_time = |v: &Value| {
        v.as_str()
            .is_some_and(|s| chrono::DateTime::parse_from_rfc3339(s).is_ok())
    };
    required(
        state["schemaVersion"] == 1
            && state["status"] == "completed"
            && state["analysisStage"] == "completed"
            && state["sourceNodeId"] == run.source_node_id
            && state["lastRunId"] == run.client_run_id
            && state["lastRunModel"] == run.model_key
            && state["sourceFingerprint"].as_str().is_some_and(|s| !s.is_empty())
            && state["sourceFingerprint"] == report["sourceFingerprint"]
            && valid_time(&state["updatedAt"])
            && valid_time(&report["createdAt"]),
    )?;
    let scene = scene(&outputs[0])?;
    let mut expected = json!({"schemaVersion":1,"rubricVersion":"2026-08-v1","scene":scene,"createdAt":report["createdAt"],
        "sourceFingerprint":state["sourceFingerprint"],"issues":[],"strengths":[]});
    let candidates = candidates(outputs, scene)?;
    if outputs.len() == 5 {
        required(candidates.is_empty())?;
        let focus = match scene["intendedFocus"].as_str() {
            Some("未确定") => "画面",
            Some(v) => v,
            None => return Err(Error::Review),
        };
        expected["summary"] = json!(format!(
            "已完成对{focus}的多维检查，本轮未发现需要优先修改的可靠问题。"
        ));
    } else {
        required(!candidates.is_empty())?;
        let aggregate = &outputs[5];
        let (mut items, options) = issues::aggregate(aggregate, &candidates)?;
        expected["summary"] = aggregate["summary"].clone();
        expected["strengths"] = aggregate["strengths"].clone();
        if !options.is_empty() {
            expected["options"] = Value::Array(options);
        }
        if outputs.len() == 6 {
            required(items.is_empty())?;
        } else {
            required(!items.is_empty())?;
            issues::ground(&mut items, &outputs[6])?;
            expected["verificationSummary"] = issues::decisions(&mut items, &outputs[7], &outputs[8])?;
            expected["issues"] = Value::Array(items);
        }
    }
    required(same(report, &expected))
}
