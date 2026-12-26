//! 生成能力草稿与文本任务共用的校验。只按协议选择默认值，显式的服务端合同优先。

use crate::text_protocol::Protocol;
use serde_json::{Value, json};

type Check<T> = Result<T, &'static str>;

fn merge(base: &mut Value, patch: &Value) -> Check<()> {
    match (base, patch) {
        (_, Value::Null) => Ok(()),
        (Value::Object(base), Value::Object(patch)) => {
            for (key, value) in patch {
                if let Some(old) = base.get_mut(key) {
                    merge(old, value)?;
                } else {
                    base.insert(key.clone(), value.clone());
                }
            }
            Ok(())
        }
        (base, patch) if std::mem::discriminant(base) == std::mem::discriminant(patch) => {
            *base = patch.clone();
            Ok(())
        }
        _ => Err("能力配置字段类型无效"),
    }
}

fn validate_version(config: &Value) -> Check<()> {
    if !config.is_null() && (!config.is_object() || config.get("version").is_some_and(|v| v != 1)) {
        return Err("模型能力配置版本无效");
    }
    Ok(())
}

fn count(refs: &Value, name: &str) -> Check<i64> {
    refs.get(name).map_or(Ok(0), |v| {
        v.as_i64()
            .filter(|n| (0..=100).contains(n))
            .ok_or("参考素材数量限制必须在 0-100 之间")
    })
}

fn references(refs: &Value) -> Check<()> {
    for (name, value) in refs.as_object().ok_or("参考素材能力配置无效")? {
        if name == "promptMaxChars" || name == "promptMaxUtf16Units" {
            if !value.as_i64().is_some_and(|n| (0..=1_000_000).contains(&n)) {
                return Err("提示词最大长度无效");
            }
        } else if matches!(
            name.as_str(),
            "minImages" | "maxImages" | "maxVideos" | "maxAudios"
        ) {
            count(refs, name)?;
        } else if (name.starts_with("min") || name.starts_with("max"))
            && !value.as_f64().is_some_and(|n| n >= 0.0)
        {
            return Err("引用素材限制必须为非负数");
        }
    }
    if count(refs, "minImages")? > count(refs, "maxImages")? {
        return Err("最少图片引用数不能超过最大图片引用数");
    }
    for kind in ["AudioDurationSeconds", "VideoDurationSeconds"] {
        let min = refs[format!("min{kind}")].as_f64().unwrap_or(0.);
        let max = refs[format!("max{kind}")].as_f64().unwrap_or(0.);
        if max > 0. && min > max {
            return Err("引用素材最小时长不能超过最大时长");
        }
    }
    Ok(())
}

fn text(protocol: Option<Protocol>, raw: &Value) -> Check<Value> {
    let mut text = json!({"streaming":true,"thinking":protocol==Some(Protocol::Responses),
        "references":{"promptMaxChars":32000,"maxImages":0,"maxImageBytes":0,"maxVideos":0,"maxVideoBytes":0}});
    merge(&mut text, raw)?;
    if text["references"]["promptMaxChars"]
        .as_i64()
        .is_some_and(|n| n <= 0)
    {
        text["references"]["promptMaxChars"] = json!(32000);
    }
    references(&text["references"])?;
    Ok(text)
}

pub(crate) fn text_streaming(protocol: Protocol, config: Option<&Value>) -> Check<bool> {
    let config = config.unwrap_or(&Value::Null);
    validate_version(config)?;
    let value = text(Some(protocol), &config["text"])?;
    Ok(value["streaming"] == true)
}

fn contains(values: &Value, default: &Value) -> bool {
    let Some(target) = default.as_str() else {
        return false;
    };
    values.as_array().is_some_and(|values| {
        values.iter().any(|v| {
            v.as_str()
                .is_some_and(|v| v.trim().eq_ignore_ascii_case(target.trim()))
        })
    })
}

fn options(values: &Value, default: &Value, optional: bool) -> Check<()> {
    let values_list = values.as_array().ok_or("模型支持的选项必须为数组")?;
    if optional && values_list.is_empty() && default == "" {
        return Ok(());
    }
    if values_list
        .iter()
        .any(|v| v.as_str().is_none_or(|v| v.trim().is_empty()))
        || !contains(values, default)
    {
        return Err("模型默认选项必须属于支持值");
    }
    Ok(())
}

fn image(protocol: &str, raw: &Value) -> Check<Value> {
    let mut image = json!({
        "references":{"promptMaxChars":32000,"maxImages":16,"maxImageBytes":31457280,"maskSupported":true},
        "size":{"parameter":"size","default":"1:1","allowCustom":true,
            "values":["auto","1:1","3:2","2:3","4:3","3:4","16:9","21:9","9:16","1024x1024","1360x1024","1024x1360","1536x1024","1024x1536","1024x1280","1280x1024","2048x880","1824x1024","1024x1824","2048x2048","2304x1728","1728x2304","2496x1664","1664x2496","1792x2240","2240x1792","3136x1344","2752x1536","1536x2752","2880x2880","3264x2448","2448x3264","3504x2336","2336x3504","2560x3200","3200x2560","3808x1632","3840x2160","2160x3840"]},
        "quality":{"supported":true,"values":["auto","low","medium","high"],"default":"auto"},
        "transparentBackground":{"supported":true,"default":false},"sequentialGeneration":{"supported":false,"default":false},
        "responseFormat":{"supported":true},"outputFormat":{"supported":true},"maxOutputs":15
    });
    match protocol {
        "gemini-image" | "grok-image" | "agnes-image" => {
            image["references"]["maskSupported"] = json!(false);
            image["size"] = json!({"parameter":"aspect_ratio","allowCustom":false,"default":"1:1",
                "values":["auto","1:1","2:3","3:2","3:4","4:3","9:16","16:9","21:9"]});
            image["maxOutputs"] = json!(4);
            image["transparentBackground"]["supported"] = json!(false);
            image["responseFormat"]["supported"] = json!(protocol == "grok-image");
            image["outputFormat"]["supported"] = json!(false);
            if protocol == "grok-image" {
                image["references"]["maxImages"] = json!(1);
                image["maxOutputs"] = json!(1);
                image["size"]["values"] = json!(["1:1", "3:4", "4:3", "9:16", "16:9", "2:3", "3:2"]);
                image["quality"] = json!({"supported":true,"values":["1k","2k"],"default":"2k"});
            } else if protocol == "agnes-image" {
                image["references"]["maxImages"] = json!(14);
                image["size"]["default"] = json!("auto");
                image["size"]["values"] = json!([
                    "auto", "1:1", "2:3", "3:2", "3:4", "4:3", "4:5", "5:4", "9:16", "16:9", "21:9"
                ]);
                image["quality"]["supported"] = json!(false);
            }
        }
        "volcengine-ark-image" | "volcengine-ark-agent-plan-image" | "volcengine-jimeng-image" => {
            image["references"]["maskSupported"] = json!(false);
            if protocol == "volcengine-jimeng-image" {
                image["references"]["maxImages"] = json!(14);
            }
            for field in [
                "quality",
                "transparentBackground",
                "responseFormat",
                "outputFormat",
            ] {
                image[field]["supported"] = json!(false);
            }
        }
        _ => {}
    }
    let max_default = image["maxOutputs"].clone();
    merge(&mut image, raw)?;
    if image["maxOutputs"] == 0 {
        image["maxOutputs"] = max_default;
    }
    if image["references"]["promptMaxChars"] == 0 {
        image["references"]["promptMaxChars"] = json!(32000);
    }
    references(&image["references"])?;
    let max = image["maxOutputs"]
        .as_i64()
        .filter(|v| (1..=100).contains(v))
        .ok_or("单次图片数量必须在 1-100 之间")?;
    if image
        .get("fixedOutputs")
        .is_some_and(|v| !v.as_i64().is_some_and(|n| (0..=max).contains(&n)))
    {
        return Err("固定图片数量必须在单次图片数量范围内");
    }
    if let Some(value) = image["responseFormat"].get("value") {
        let format = value
            .as_str()
            .ok_or("图片响应格式无效")?
            .trim()
            .to_ascii_lowercase();
        if !matches!(format.as_str(), "" | "url" | "b64_json") {
            return Err("图片响应格式无效");
        }
        image["responseFormat"]["value"] = json!(format);
    }
    let size = &mut image["size"];
    match size["parameter"].as_str() {
        Some("none") => {
            if let Some(obj) = size.as_object_mut() {
                obj.remove("presets");
            }
            size["values"] = json!([]);
            size["default"] = json!("auto");
            size["allowCustom"] = json!(false);
        }
        Some("size" | "aspect_ratio") => {
            if size["default"].as_str().is_none_or(|s| s.trim().is_empty()) {
                return Err("请配置默认图片尺寸或比例");
            }
            if size["allowCustom"] == false {
                options(&size["values"], &size["default"], false)?;
            }
        }
        _ => return Err("图片尺寸参数无效"),
    }
    if image["quality"]["supported"] == true {
        options(&image["quality"]["values"], &image["quality"]["default"], false)?;
    } else {
        image["quality"]["values"] = json!([]);
        image["quality"]["default"] = json!("auto");
    }
    for property in ["transparentBackground", "sequentialGeneration"] {
        if image[property]["supported"] == false {
            image[property]["default"] = json!(false);
        }
    }
    Ok(image)
}

fn duration(value: &Value) -> Check<()> {
    let number = |key: &str| value[key].as_i64().ok_or("视频时长参数无效");
    let default = number("default")?;
    match value["selection"].as_str() {
        Some("range") => {
            let (min, max, step) = (number("min")?, number("max")?, number("step")?);
            let continuous = value
                .get("continuous")
                .unwrap_or(&Value::Bool(false))
                .as_bool()
                .ok_or("视频时长选项无效")?;
            let fractional = value
                .get("fractionalMin")
                .map_or(Some(0.), Value::as_f64)
                .ok_or("视频小数时长无效")?;
            if min < 1
                || max > 3600
                || step < 1
                || !(min..=max).contains(&default)
                || (!continuous && (default - min) % step != 0)
                || (fractional != 0. && (!continuous || fractional < 0.92 || fractional > min as f64))
            {
                return Err("视频时长范围或默认值无效");
            }
        }
        Some("enum") => {
            let values = value["values"].as_array().ok_or("缺少视频时长列表")?;
            if values.len() > 100
                || !values.contains(&value["default"])
                || values.iter().enumerate().any(|(i, v)| {
                    !v.as_i64().is_some_and(|n| n == -1 || (1..=3600).contains(&n))
                        || values[..i].contains(v)
                })
            {
                return Err("视频时长列表或默认值无效");
            }
        }
        _ => return Err("视频时长选择方式无效"),
    }
    Ok(())
}

fn video(protocol: &str, raw: &Value, explicit: bool) -> Check<Value> {
    let mut video = json!({
        "references":{"promptMaxChars":0,"promptMaxUtf16Units":0,"minImages":0,"maxImages":9,"maxImageBytes":31457280,
            "maxVideos":0,"maxVideoBytes":0,"maxVideoDurationSeconds":0,"maxAudios":0,"maxAudioBytes":0,"maxAudioDurationSeconds":0},
        "duration":{"selection":"range","min":1,"max":15,"step":1,"default":6},
        "ratios":["16:9","9:16","1:1","4:3","3:4","21:9"],"defaultRatio":"16:9",
        "resolutions":["480p","720p","1080p","1440p","2160p"],"defaultResolution":"720p",
        "generateAudio":{"supported":false,"default":false},"watermark":{"supported":false,"default":false},
        "draft":{"supported":false,"default":false},"returnLastFrame":{"supported":false,"default":false},
        "operations":["text_to_video","image_to_video"],"defaultOperation":"text_to_video"
    });
    match protocol {
        "newapi-video-references" => {
            video["operations"] = json!(["text_to_video", "image_to_video", "reference_to_video"]);
            video["generateAudio"]["supported"] = json!(true);
        }
        "gemini-veo" | "google-gemini-veo" => {
            video["duration"] = json!({"selection":"enum","values":[4,6,8],"default":6});
            video["resolutions"] = json!(["720p", "1080p"]);
        }
        "volcengine-jimeng-video" => {
            video["duration"] = json!({"selection":"enum","values":[5,10],"default":5});
            video["resolutions"] = json!(["720p"]);
        }
        "volcengine-ark-video"
        | "volcengine-ark-agent-plan-video"
        | "newapi-channel-1"
        | "newapi-channel-2"
        | "video-generations-json" => {
            merge(
                &mut video["references"],
                &json!({"maxVideos":3,"maxAudios":3,"maxVideoBytes":209715200,
                "maxAudioBytes":15728640,"maxVideoDurationSeconds":15,"maxAudioDurationSeconds":15}),
            )?;
            video["generateAudio"] = json!({"supported":true,"default":true});
            if protocol.starts_with("volcengine-") {
                video["operations"] = json!(["text_to_video", "image_to_video", "reference_to_video"]);
                video["references"]["minVideoDurationSeconds"] = json!(2);
                video["references"]["minAudioDurationSeconds"] = json!(2);
                video["watermark"]["supported"] = json!(true);
            }
            if protocol == "newapi-channel-1" || protocol.starts_with("volcengine-") {
                video["resolutions"] = json!(["480p", "720p", "1080p"]);
            }
        }
        _ => {}
    }
    if explicit {
        if !raw.is_object() {
            return Err("当前视频模型能力尚未加载，请在设置中刷新模型列表");
        }
        video = raw.clone();
    } else {
        merge(&mut video, raw)?;
    }
    references(&video["references"])?;
    duration(&video["duration"])?;
    for (list, default, optional) in [
        ("ratios", "defaultRatio", true),
        ("resolutions", "defaultResolution", true),
        ("operations", "defaultOperation", false),
    ] {
        options(&video[list], &video[default], optional)?;
    }
    if let Some(limits) = video.get("operationReferences").filter(|v| !v.is_null()) {
        for (op, limits) in limits.as_object().ok_or("分模式引用限制无效")? {
            if !contains(&video["operations"], &json!(op)) {
                return Err("参考素材限制对应的生成模式不存在");
            }
            let mut refs = video["references"].clone();
            merge(&mut refs, limits)?;
            references(&refs)?;
        }
    }
    Ok(video)
}

pub fn normalize(req: &Value) -> Check<Value> {
    if !req.is_object()
        || [
            "model",
            "protocol",
            "interfaceType",
            "videoCapabilitiesVersion",
            "capability",
            "category",
            "type",
        ]
        .iter()
        .any(|k| !req[*k].is_null() && !req[*k].is_string())
    {
        return Err("模型能力配置无效");
    }
    let field = |keys: &[&str]| {
        keys.iter()
            .filter_map(|key| req[*key].as_str())
            .map(str::trim)
            .find(|s| !s.is_empty())
            .unwrap_or("")
            .to_ascii_lowercase()
    };
    let protocol = field(&["protocol", "interfaceType"]);
    let config = &req["capabilityConfig"];
    validate_version(config)?;
    if !field(&["videoCapabilitiesVersion"]).is_empty() {
        return Ok(json!({"version":1,"video":video(&protocol,&config["video"],true)?}));
    }
    if !matches!(
        field(&["capability", "type", "category"]).as_str(),
        "" | "text" | "image" | "video" | "audio"
    ) {
        return Err("模型能力类型无效");
    }
    Ok(json!({"version":1,
        "text":text(Protocol::resolve(&protocol),&config["text"])?,
        "image":image(&protocol,&config["image"])?,
        "video":video(&protocol,&config["video"],false)?
    }))
}
