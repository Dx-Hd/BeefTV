use super::*;

fn pixels(raw: &str) -> &str {
    match raw {
        "1:1" => "1024x1024",
        "3:2" => "1536x1024",
        "2:3" => "1024x1536",
        "4:3" => "1360x1024",
        "3:4" => "1024x1360",
        "16:9" => "1824x1024",
        "9:16" => "1024x1824",
        "21:9" => "2352x1008",
        _ => raw,
    }
}
fn dims(raw: &str, sep: char) -> Option<(u32, u32)> {
    let (x, y) = raw.split_once(sep)?;
    let w = x.trim().parse::<u32>().ok()?;
    let h = y.trim().parse::<u32>().ok()?;
    (w > 0 && h > 0).then_some((w, h))
}
fn area(s: &str) -> f64 {
    let v = s.trim().to_ascii_lowercase();
    if let Some((w, h)) = dims(&v, 'x') {
        return f64::from(w) * f64::from(h);
    }
    v.strip_suffix('k')
        .and_then(|n| n.parse::<f64>().ok())
        .filter(|n| n.is_finite() && *n > 0.0)
        .map(|n| (n * 1024.).powi(2))
        .unwrap_or_default()
}
fn size(cap: &Value, raw: &str) -> Option<String> {
    let clean = raw.trim().replace('×', "x");
    let value = clean.as_str();
    if value.is_empty() || value.eq_ignore_ascii_case("auto") {
        return None;
    }
    if !cap.is_object() {
        return Some(pixels(value).to_owned());
    }
    let ratio = dims(value, ':');
    let pixel = dims(&value.to_ascii_lowercase(), 'x');
    if cap["parameter"] == "aspect_ratio" {
        if ratio.is_some() {
            return Some(clean);
        }
        let (x, y) = pixel?;
        let (mut a, mut b) = (x, y);
        while b > 0 {
            (a, b) = (b, a % b);
        }
        return Some(format!("{}:{}", x / a, y / a));
    }
    let fallback = field(cap, "default").trim();
    let values = cap["values"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    if ratio.is_none() {
        if let Some(allowed) = values
            .iter()
            .filter_map(Value::as_str)
            .find(|s| s.eq_ignore_ascii_case(value))
        {
            return Some(allowed.to_owned());
        }
    } else {
        for preset in cap["presets"].as_array().into_iter().flatten() {
            let tier = field(preset, "tier");
            let result = field(preset, "size");
            if preset["ratio"] == value
                && !result.is_empty()
                && (tier.is_empty() || fallback.is_empty() || tier.eq_ignore_ascii_case(fallback))
            {
                return Some(result.to_owned());
            }
        }
    }
    let (w, h) = ratio.or(pixel)?;
    let requested = f64::from(w) / f64::from(h);
    if cap["allowCustom"] != true {
        let options = values.iter().filter_map(Value::as_str);
        let best = options
            .clone()
            .filter_map(|s| {
                let (x, y) = dims(&s.to_ascii_lowercase(), 'x')?;
                Some((
                    s,
                    ((f64::from(x) / f64::from(y)).ln() - requested.ln()).abs(),
                ))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1));
        return best
            .map(|p| p.0.to_owned())
            .or_else(|| (!fallback.is_empty()).then(|| pixels(fallback).to_owned()))
            .or_else(|| options.into_iter().next().map(str::to_owned));
    }
    if pixel.is_some() {
        return Some(clean);
    }
    let mut area = area(pixels(value)).max(area(fallback));
    if area <= 0. {
        area = 1024. * 1024.;
    }
    let align = |n: f64| ((n.sqrt() / 16.).round() * 16.).max(16.) as u64;
    Some(format!(
        "{}x{}",
        align(area * requested),
        align(area / requested)
    ))
}
pub(super) fn build(cfg: &Value, cap: &Value, refs: &[Reference<'_>]) -> Value {
    let mut out = json!({});
    if let Some(value) = size(&cap["size"], field(cfg, "size")) {
        out["size"] = json!(value);
    }
    let q = field(cfg, "quality").trim();
    if !q.is_empty()
        && !q.eq_ignore_ascii_case("auto")
        && (!cap.is_object() || cap["quality"]["supported"] == true)
    {
        let allowed = cap["quality"]["values"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        if allowed.is_empty() {
            out["quality"] = json!(q);
        } else if let Some(value) = allowed
            .iter()
            .filter_map(Value::as_str)
            .find(|s| s.eq_ignore_ascii_case(q))
        {
            out["quality"] = json!(value);
        }
    }
    let count = |key: &str| {
        cfg[key]
            .as_u64()
            .or_else(|| field(cfg, key).parse().ok())
            .filter(|v| *v > 0)
    };
    if let Some(n) = count("count") {
        out["n"] = json!(n);
    }
    if !field(cfg, "seedreamOutputFormat").is_empty() {
        out["output_format"] = cfg["seedreamOutputFormat"].clone();
    }
    if flag(&cfg["transparentBackground"]) == Some(true) {
        out["background"] = json!("transparent");
        out["output_format"] = json!("png");
    }
    if cfg["seedreamMode"] == "layers" {
        out["layer_decomposition"] = json!(true);
    }
    let limit = 15usize.saturating_sub(refs.iter().filter(|r| r.role != "mask").count());
    if (!cap.is_object() || cap["sequentialGeneration"]["supported"] == true)
        && let Some(n) = count("seedreamMaxImages")
            .map(|v| v.min(limit as u64))
            .filter(|v| *v > 1)
    {
        out["sequential_image_generation"] = json!("auto");
        out["sequential_image_generation_options"] = json!({"max_images":n});
    }
    if !field(cfg, "seedreamOptimize").is_empty() {
        out["optimize_prompt_options"] = json!({"mode":cfg["seedreamOptimize"]});
    }
    if let Some(v) = flag(&cfg["seedreamWatermark"]) {
        out["watermark"] = json!(v);
    }
    out
}
