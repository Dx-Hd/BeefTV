//! Expand a single Axum settings route into independently typed OpenAPI operations.
//! Authorization still runs on the original route in the workspace gateway.
use super::*;
use beeftv_domain::pricing::{Kind, contract::*, upscale_modes};

fn names(kind: Kind) -> (&'static str, &'static str) {
    match kind {
        Kind::Video => ("VideoPointRates", "视频"),
        Kind::Image => ("ImagePointRates", "图片"),
        Kind::Audio => ("AudioPointRates", "音频"),
        Kind::Text => ("TextPointRates", "文本"),
        Kind::Art => ("ArtCritiquePointRates", "美术评审"),
        Kind::Upscale => ("UpscalePointRates", "超分辨率"),
        Kind::Transcription => ("TranscriptionPointRates", "语音转写"),
    }
}

fn integer(min: i64, max: i64) -> Value {
    json!({"type":"integer","format":"int64","minimum":min,"maximum":max})
}
fn flag() -> Value {
    json!({"type":"boolean","default":false})
}
fn model() -> Value {
    json!({"type":"string","minLength":1,"maxLength":MAX_MODEL_BYTES,
        "description":format!("非空模型标识。去除首尾空白后，UTF-8 编码最多 {MAX_MODEL_BYTES} 字节。")})
}

fn priced(kind: Kind, mut fields: Value) -> Value {
    for &(key, min, max) in kind.price_fields() {
        fields[key] = integer(min, max);
    }
    let required: Vec<_> = fields.as_object().unwrap().keys().collect();
    json!({"type":"object","properties":fields,"required":required})
}

fn tiers(limit: usize, item: Value) -> Value {
    json!({"type":"array","nullable":true,"maxItems":limit,"items":item,
        "description":"可选的分档价格。相同参数组合不能重复。"})
}

fn token(description: &str) -> Value {
    json!({"type":"string","minLength":1,"maxLength":MAX_TAG_CHARS,"description":description})
}

fn video(key: Value) -> Value {
    let mut row = priced(
        Kind::Video,
        json!({
            "modelKey":key,"resolution":token("分辨率标识，仅限字母、数字、点、连字符和下划线。3 至 4 位纯数字会补上 p。")
        }),
    );
    for name in VIDEO_OPTIONS {
        row["properties"][name] = flag();
    }
    let count = integer(0, MAX_VIDEO_REFERENCES);
    let mut reference = priced(
        Kind::Video,
        json!({
            "referenceImages":count,"referenceVideos":count,"referenceAudios":count,
        }),
    );
    reference["description"] = json!(format!(
        "三类参考素材合计 1 至 {MAX_VIDEO_REFERENCES} 个。指定帧位置时必须指定 operation，且图片数至少等于帧位置数。"
    ));
    let roles = std::iter::once("").chain(FRAME_ROLES).collect::<Vec<_>>();
    reference["properties"]["frameRoles"] = json!({"type":"string","enum":roles,"default":""});
    reference["properties"]["operation"] = json!({"type":"string","enum":["","image_to_video","reference_to_video"],
        "description":"未指定帧位置时只能省略、留空或选 reference_to_video。指定位置时不能留空。"});
    reference["properties"]["generateAudio"] = flag();
    row["properties"]["referenceRates"] = tiers(VIDEO_REFERENCE_LIMIT, reference);
    row
}

fn image(key: Value) -> Value {
    let mut row = priced(
        Kind::Image,
        json!({
            "modelKey":key,"size":{"type":"string","pattern":"^[0-9]{2,5}[xX][0-9]{2,5}$","example":"1024x1024"},
            "quality":token("画质标识，仅限字母、数字、点、连字符和下划线，不能为 auto。")
        }),
    );
    row["properties"]["allowReferenceImage"] = flag();
    let reference = priced(
        Kind::Image,
        json!({"referenceImages":integer(2,MAX_IMAGE_REFERENCES)}),
    );
    row["properties"]["referenceRates"] = tiers(IMAGE_REFERENCE_LIMIT, reference);
    let mut advanced = priced(
        Kind::Image,
        json!({"referenceImages":integer(0,MAX_IMAGE_REFERENCES)}),
    );
    advanced["properties"]["hasMask"] = flag();
    advanced["properties"]["transparentBackground"] = flag();
    advanced["description"] = json!("蒙版和透明背景至少开启一项。开启蒙版时至少需要一张参考图。");
    advanced["anyOf"] = json!([
        {"required":["hasMask"],"properties":{"hasMask":{"type":"boolean","enum":[true]},"referenceImages":{"type":"integer","minimum":1}}},
        {"required":["transparentBackground"],"properties":{"transparentBackground":{"type":"boolean","enum":[true]},"hasMask":{"type":"boolean","enum":[false]}}}
    ]);
    row["properties"]["advancedRates"] = tiers(IMAGE_ADVANCED_LIMIT, advanced);
    row
}

fn audio(key: Value) -> Value {
    let mut row = priced(
        Kind::Audio,
        json!({
            "modelKey":key,"voice":{"type":"string","minLength":1,"maxLength":120,"description":"音色标识，最多 120 个 UTF-8 字节。"},
            "format":{"type":"string","enum":AUDIO_FORMATS,"description":"保存为小写格式名。"}
        }),
    );
    let mut fields =
        json!({"referenceAudios":integer(0,MAX_AUDIO_REFERENCES),"samePrice":{"type":"boolean"}});
    for name in AUDIO_OPTIONS {
        fields[name] = json!({"type":"string","minLength":1,"maxLength":24,
            "pattern":if name=="audioPitch" {r"^-?[0-9]+(?:\.[0-9]+)?$"}else{r"^[0-9]+(?:\.[0-9]+)?$"}});
    }
    let selectors: Vec<_> = fields.as_object().unwrap().keys().cloned().collect();
    let mut advanced = priced(Kind::Audio, fields);
    advanced["description"] = json!(
        "语速为正数，音量不能为负。无参考音频且语速、音高、音量为 1、0、1 时使用基础价格，不重复建档。samePrice 为 true 时沿用基础价格，否则必须填写积分和成本。"
    );
    advanced["required"] = json!(selectors);
    let amounts: Vec<_> = Kind::Audio.price_fields().iter().map(|p| p.0).collect();
    advanced["oneOf"] = json!([
        {"properties":{"samePrice":{"type":"boolean","enum":[true]}}},
        {"properties":{"samePrice":{"type":"boolean","enum":[false]}},"required":amounts}
    ]);
    row["properties"]["advancedRates"] = tiers(AUDIO_ADVANCED_LIMIT, advanced);
    row
}

fn upscale() -> Value {
    let mut row = priced(
        Kind::Upscale,
        json!({
            "mediaType":{"type":"string"},"mode":{"type":"string"},"model":model(),
            "scale":integer(1,4),"outputFormat":{"type":"string"},"maxSourcePixels":integer(1,MAX_PIXELS)
        }),
    );
    let variants = upscale_modes()
        .iter()
        .map(|mode| {
            json!({"properties":{
                "mediaType":{"type":"string","enum":[mode["mediaType"]]},
                "mode":{"type":"string","enum":[mode["mode"]]},
                "model":{"type":"string","enum":mode["models"]},
                "scale":{"type":"integer","enum":mode["scales"]},
                "outputFormat":{"type":"string","enum":mode["outputFormats"]}
            }})
        })
        .collect::<Vec<_>>();
    row["oneOf"] = Value::Array(variants);
    row
}

fn item(kind: Kind) -> Value {
    let mut key = model();
    key["pattern"] = json!(r".*\S.*::.*\S.*");
    key["description"] = json!(format!(
        "渠道 ID 与模型 ID 以 :: 连接，两侧均不能为空。最多 {MAX_MODEL_BYTES} 个 UTF-8 字节。"
    ));
    match kind {
        Kind::Video => video(key),
        Kind::Image => image(key),
        Kind::Audio => audio(key),
        Kind::Transcription => priced(kind, json!({"modelId":model()})),
        Kind::Upscale => upscale(),
        Kind::Text | Kind::Art => {
            let mut fields = json!({"modelKey":key,"maxOutputTokens":integer(1,MAX_TOKENS)});
            if kind == Kind::Art {
                fields["stage"] = json!({"type":"string","enum":ART_STAGES});
                for (name, max) in ART_LIMITS {
                    fields[name] = integer(1, max);
                }
            }
            priced(kind, fields)
        }
    }
}

pub(super) fn add_schemas(schemas: &mut Value) {
    for (_, kind) in Kind::SETTINGS {
        let (name, label) = names(kind);
        schemas[format!("{name}Item")] = item(kind);
        let mut write = json!({"type":"object","required":["revision","items"],"properties":{
            "revision":integer(0,MAX_REVISION-1),
            "items":{"type":"array","maxItems":MAX_ITEMS,"items":{"$ref":format!("#/components/schemas/{name}Item")},
                "description":"本次替换的完整列表。空数组清空全部费率，相同模型和参数组合不能重复。"}
        }});
        write["title"] = json!(format!("保存{label}费率"));
        write["properties"]["revision"]["description"] =
            json!("当前读取的费率版本，首次保存为 0。版本不符时返回 409。");
        let mut saved = write.clone();
        saved["title"] = json!(format!("{label}费率"));
        saved["properties"]["revision"] = integer(0, MAX_REVISION);
        saved["properties"]["revision"]["description"] =
            json!("当前保存的版本。每次写入成功递增 1。");
        for &(key, version) in kind.format_versions() {
            saved["properties"][key] = json!({"type":"integer","enum":[version],"description":"服务端标记的分档格式版本。"});
            saved["required"].as_array_mut().unwrap().push(json!(key));
        }
        schemas[format!("{name}Write")] = write;
        schemas[name] = saved;
    }
}

pub(super) fn describe(entry: &mut Value, method: &str, kind: Kind) {
    let (name, label) = names(kind);
    let verb = if method == "PUT" { "保存" } else { "读取" };
    entry["summary"] = json!(format!("{verb}{label}积分费率"));
    entry["description"] = json!(
        "登录账号需有积分定价权限，最高管理员可管理定价。定价授权不包含团队账本管理权限。读取后用同一版本整体替换费率。"
    );
    if method == "PUT" {
        entry["requestBody"] = json!({"required":true,"content":{"application/json":{
            "schema":{"$ref":format!("#/components/schemas/{name}Write")}
        }}});
        entry["responses"]["400"] =
            failure("缺少当前版本或完整列表，或模型、参数、价格和分档不符合要求。");
    }
    if method != "HEAD" {
        entry["responses"]["200"] = success(
            "当前生效的费率表",
            json!({"$ref":format!("#/components/schemas/{name}")}),
        );
    }
    entry["responses"]["409"] = failure("版本已变化或当前定价记录无法读取。请重新获取费率并核对。");
    entry["responses"]["401"] = failure("登录会话无效或已过期。");
    entry["responses"]["403"] = failure("当前账号没有积分定价权限。");
}
