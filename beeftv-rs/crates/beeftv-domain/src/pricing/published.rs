//! 供应商参考价只取公示表。积分、预留额和按量结算金额分别展示。
use super::{Catalog, Target, normalize::resolution};
use beeftv_core::{AppError, Result};
use serde_json::{Value, json};

fn money(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
        .filter(|n| n.is_finite() && *n >= 0.0 && *n < 1e12)
}
fn round(n: f64) -> f64 {
    (n * 10000.0).round() / 10000.0
}
fn unknown(reason: &str) -> Value {
    json!({"amount":null,"basis":reason,"text":reason})
}
fn variable(reason: &str) -> Value {
    json!({"amount":null,"basis":reason,"text":reason,"label":"按量结算","variable":true})
}
fn known(n: f64, basis: String, approx: bool) -> Value {
    if !(0.0..1e12).contains(&n) {
        return unknown("价格超出可用范围");
    }
    let amount = round(n);
    let label = format!("{}¥{amount}", if approx { "约 " } else { "" });
    json!({"amount":amount,"basis":basis,"label":label,"approx":approx,"text":format!("{label}（{basis}）")})
}
fn reserve(n: f64) -> Value {
    let value = round(n);
    let text = format!("预计先预留 ¥{value}，实际费用以结算为准");
    json!({"amount":null,"reserve":value,"variable":true,"basis":text,"text":text})
}
fn image_tier(raw: &str, by_area: bool) -> Option<&'static str> {
    let size = raw.to_ascii_uppercase().replace('×', "X");
    match size.as_str() {
        "1K" => return Some("1K"),
        "1.5K" if by_area => return Some("1K"),
        "2K" => return Some("2K"),
        "3K" | "4K" if by_area => return Some("2K"),
        "4K" => return Some("4K"),
        _ => {}
    }
    let (w, h) = size.split_once('X')?;
    let x = w.parse::<u32>().ok()? as u64;
    let y = h.parse::<u32>().ok()? as u64;
    if x == 0 || y == 0 {
        return None;
    }
    if by_area {
        return Some(if x * y <= 2_610_000 { "1K" } else { "2K" });
    }
    Some(match x.min(y) {
        0..=1024 => "1K",
        1025..=2048 => "2K",
        _ => "4K",
    })
}
fn tier_price(rates: &Value, res: &str) -> Option<f64> {
    rates
        .as_object()?
        .iter()
        .find_map(|(key, v)| (resolution(key) == res).then(|| money(v)).flatten())
}
fn quote(table: &Value, t: &Target) -> Option<Value> {
    let count = match t.param("count") {
        "" => 1,
        s => s.parse::<u32>().ok()?,
    };
    if count == 0 || count > 2000 {
        return None;
    }
    let count = f64::from(count);
    if let Some(reserved) = money(&table["invoice_billing"]["reservation_cny"]) {
        return Some(reserve(reserved * count));
    }
    match t.kind.as_str() {
        "image" if table["image_price_table"].is_object() => {
            let image = &table["image_price_table"];
            let prices = image["output"].as_object()?;
            let area = prices.contains_key("standard");
            let raw = match t.param("size") {
                "" | "auto" => image["default_size"].as_str()?,
                s => s,
            };
            let tier = image_tier(raw, area)?;
            let mut quality = match t.param("quality") {
                "" | "auto" | "any" => image["auto_quality"]
                    .as_str()
                    .or_else(|| image["default_quality"].as_str())
                    .unwrap_or_default()
                    .to_owned(),
                q => q.to_ascii_lowercase(),
            };
            if t.param("seedreamMode") == "layers" {
                let p = money(&image["output"]["layers"][tier])?;
                return Some(variable(&format!("每层 ¥{p}，按实际图层数量结算")));
            }
            if prices.len() == 1 && !prices.contains_key(&quality) {
                quality = prices.keys().next()?.clone();
            }
            let unit = money(&prices.get(&quality)?[tier])?;
            let refs = (t.reference_images - i64::from(area)).max(0);
            let price = money(&image["reference"]).unwrap_or(0.0);
            Some(known(
                unit * count + price * refs as f64,
                format!("{tier} {quality} ¥{unit}/张 × {count}，额外参考图 {refs} 张 × ¥{price}"),
                false,
            ))
        }
        "video" => {
            let res = resolution(t.param("vquality"));
            if res.is_empty() {
                return None;
            }
            let seconds = t.param("seconds").parse::<f64>().unwrap_or(0.0);
            if seconds <= 0.0 || !seconds.is_finite() {
                return Some(variable("时长未定，按实际时长结算"));
            }
            let legacy = table["rates"]
                .as_object()
                .and_then(|m| m.iter().find(|(k, _)| resolution(k) == res))
                .map(|(_, v)| v);
            if t.reference_videos > 0
                && tier_price(&table["video_input_per_second_cny"], &res) != Some(0.0)
            {
                return Some(variable("含参考视频，按实际使用量结算"));
            }
            if t.reference_images > 0 && table["reference_invoice"].is_object() {
                let invoice = &table["reference_invoice"];
                return Some(reserve(
                    money(&invoice["reserve_usd"])? * money(&invoice["usd_cny"])? * 1.5 * count,
                ));
            }
            let unit = tier_price(&table["per_second_cny"], &res).or_else(|| {
                legacy
                    .filter(|_| table["mode"] == "seconds")
                    .and_then(|q| money(&q["output"]))
            });
            if let Some(unit) = unit {
                let free = table["free_reference_images"].as_i64().unwrap_or(0).max(0);
                let ref_price = money(&table["reference_image_cny"])
                    .or_else(|| money(&table["reference_image"]))
                    .unwrap_or(0.0);
                let refs = (t.reference_images - free).max(0);
                return Some(known(
                    (unit * seconds + ref_price * refs as f64) * count,
                    format!(
                        "{res} ¥{unit}/秒 × {seconds} 秒，额外参考图 {refs} 张 × ¥{ref_price}，共 {count} 个视频"
                    ),
                    false,
                ));
            }
            if let Some(row) = table["video_official"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|row| {
                    row["resolution"]
                        .as_str()
                        .is_some_and(|v| resolution(v) == res)
                })
            {
                return Some(known(
                    money(&row["output_per_second_cny"])? * seconds * count,
                    format!("{res}，按 Token 折算 {seconds} 秒"),
                    true,
                ));
            }
            if (legacy.is_some() && table["mode"] == "tokens")
                || table["video_token_rates"].as_array().is_some_and(|items| {
                    items.iter().any(|r| {
                        r["resolution"]
                            .as_str()
                            .is_some_and(|s| resolution(s) == res)
                    })
                })
            {
                return Some(variable("按实际视频 Token 结算"));
            }
            None
        }
        "audio" if table["mode"] == "tokens" => {
            let chars = t.text.trim().chars().count();
            if chars == 0 {
                return None;
            }
            let unit = money(&table["input_cny"])?;
            Some(known(
                unit * chars as f64 * count / 1_000_000.0,
                format!("{chars} 字 × ¥{unit}/百万字 × {count} 次"),
                true,
            ))
        }
        "image" | "audio" => {
            let price = money(&table["per_request_cny"])?;
            Some(known(
                price * count,
                format!("¥{price}/次 × {count} 次"),
                false,
            ))
        }
        _ => None,
    }
}

pub fn reference_prices(catalog: &Catalog, targets: &[Target]) -> Result<Value> {
    let mut items = vec![];
    let mut total = 0.0;
    let mut priced = 0;
    let mut approx = false;
    for t in targets {
        t.validate()?;
        if !matches!(t.kind.as_str(), "video" | "image" | "audio") {
            return Err(AppError::bad_request("参考价格请求类型无效"));
        }
        let row = catalog
            .pricing(t)
            .and_then(|p| quote(p, t))
            .unwrap_or_else(|| unknown("此模型或参数暂无渠道公示价格"));
        if let Some(n) = row["amount"].as_f64() {
            priced += 1;
            total += n;
            approx |= row["approx"] == true;
        }
        items.push(row);
    }
    let unknown = targets.len() - priced;
    let total = round(total);
    let text = if priced == 0 {
        "暂无价格，按渠道实际计费".into()
    } else {
        format!(
            "已知部分{} ¥{total}，另有 {unknown} 项费用未定",
            if approx { "约" } else { "" }
        )
    };
    Ok(
        json!({"items":items,"summary":{"amount":total,"priced":priced,"unknown":unknown,"approx":approx,"text":text}}),
    )
}
