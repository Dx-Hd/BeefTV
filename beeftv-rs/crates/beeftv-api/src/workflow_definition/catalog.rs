//! 两个编辑器共用同一份选择目录。个人仅用当前工作区的配置，团队仅消费可报价的模型。
use super::*;
use beeftv_core::{connection, model_config};
use beeftv_domain::pricing::{self, Catalog};

pub(super) struct Choices {
    models: Vec<Value>,
    pub(super) official: bool,
    team: bool,
}

impl Choices {
    pub(super) async fn load(state: &AppState, team: bool) -> Result<Self, AppError> {
        let (mut models, official) = if team {
            let catalog = crate::routes_pricing::catalog(state).await?;
            let mut visible = catalog.team_models(&state.db, false).await?;
            (
                visible["models"]
                    .as_array_mut()
                    .map(std::mem::take)
                    .unwrap_or_default(),
                false,
            )
        } else {
            let dir = state.db.data_dir();
            let mut stored = model_config::load(dir)?;
            crate::routes_connection::project_catalog(dir, &mut stored.config)?;
            (
                Catalog::workflow_models(&stored),
                connection::resolve(dir).is_ok(),
            )
        };
        models.retain(|m| {
            m["protocol"]
                .as_str()
                .is_some_and(|p| !p.is_empty() && state.plugin_registry.blocked_reason(p).is_none())
        });
        Ok(Self {
            models,
            official,
            team,
        })
    }
    pub(super) fn find(&self, kind: &str, value: &str, vision: bool) -> Option<&Value> {
        self.models.iter().find(|m| {
            m["modelKey"] == value && m["capability"] == kind && (!vision || sees_images(m))
        })
    }
    pub(super) fn unique(&self, kind: &str, name: &str) -> Option<&Value> {
        let mut candidates = self.models.iter().filter(|m| {
            m["capability"] == kind
                && m["modelKey"]
                    .as_str()
                    .and_then(|v| v.split_once("::"))
                    .is_some_and(|(_, model)| model == name)
        });
        let model = candidates.next()?;
        candidates.next().is_none().then_some(model)
    }
    pub(super) fn operations(self) -> Vec<Value> {
        let mut ops = core_operations(self.team);
        for op in &mut ops {
            let describe = op["id"] == "image.describe";
            let Some(field) = op["fields"].as_array_mut().and_then(|fields| {
                fields
                    .iter_mut()
                    .find(|f| f["key"] == "modelOption" || f["key"] == "channelId")
            }) else {
                continue;
            };
            let channel = field["key"] == "channelId";
            let mut options = vec![];
            if channel {
                if self.official {
                    options.push(json!({"label":"官方算力","value":"beeftv"}));
                }
            } else {
                let kind = op["outputType"].as_str().unwrap_or_default();
                for model in &self.models {
                    if model["capability"] != kind || describe && !sees_images(model) {
                        continue;
                    }
                    let mut option =
                        json!({"label":model["displayName"],"value":model["modelKey"]});
                    if let Some(c) = public_capabilities(&model["capabilityConfig"], kind) {
                        option["capabilities"] = c;
                    }
                    options.push(option);
                }
            }
            if options.is_empty() {
                op["unavailableReason"] = json!(if self.team {
                    "当前团队没有可用的已计价模型"
                } else if channel {
                    "请先连接个人官方算力"
                } else if describe {
                    "请先配置支持识图的文本模型"
                } else {
                    "请先配置对应类型的可用模型"
                });
            }
            for f in op["fields"].as_array_mut().unwrap() {
                if f["key"] == "modelOption" || f["key"] == "channelId" {
                    f["options"] = Value::Array(options);
                    break;
                }
            }
        }
        ops
    }
}

fn sees_images(m: &Value) -> bool {
    let config = &m["capabilityConfig"];
    !config.is_object()
        || config["text"]["references"]["maxImages"]
            .as_u64()
            .is_some_and(|n| n > 0)
}

// 能力声明可来自任意第三方插件。编辑器只读展示和下拉框所需的有限值。
fn public_capabilities(config: &Value, kind: &str) -> Option<Value> {
    let c = config.get(kind)?.as_object()?;
    let mut cap = json!({});
    for name in [
        "defaultRatio",
        "defaultResolution",
        "maxOutputs",
        "fixedOutputs",
        "durationSupported",
        "maxSeconds",
        "minSeconds",
    ] {
        if let Some(v) = c
            .get(name)
            .filter(|v| v.is_number() || v.is_boolean() || v.as_str().is_some_and(choice))
        {
            cap[name] = v.clone();
        }
    }
    for name in ["ratios", "resolutions", "durations", "seconds"] {
        if let Some(values) = c.get(name).and_then(Value::as_array) {
            cap[name] = Value::Array(
                values
                    .iter()
                    .filter(|v| v.is_number() || v.as_str().is_some_and(choice))
                    .take(128)
                    .cloned()
                    .collect(),
            );
        }
    }
    for k in [
        "maxImages",
        "maxVideos",
        "maxAudios",
        "maxImageBytes",
        "maxVideoBytes",
        "maxAudioBytes",
        "promptMaxChars",
        "maskSupported",
    ] {
        let v = &config[kind]["references"][k];
        if v.is_u64() || v.is_boolean() {
            cap["references"][k] = v.clone();
        }
    }
    Some(json!({"version":1,(kind):cap}))
}
fn choice(v: &str) -> bool {
    v.len() <= 64
        && v.chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | ':' | ' '))
}

pub(super) fn media(team: bool) -> Vec<Value> {
    let number = |key: &str, label: &str| json!({"key":key,"label":label,"type":"number"});
    let select = |key: &str, label: &str, options: Value| json!({"key":key,"label":label,"type":"select","options":options});
    let op = |id: &str, name: &str, port: &str, kind: &str, fields: Value| {
        json!({"id":id,"version":1,"name":name,"outputType":kind,
        "inputs":[{"id":port,"label":if port=="image"{"图片"}else{"视频"},"mediaType":port,"required":true,"multiple":false}],"fields":fields})
    };
    let crop = json!([
        number("x", "左侧比例"),
        number("y", "顶部比例"),
        number("width", "宽度比例"),
        number("height", "高度比例")
    ]);
    let mut out = vec![
        op("image.crop", "裁切", "image", "image", crop.clone()),
        op(
            "image.resize",
            "调整尺寸",
            "image",
            "image",
            json!([
                number("longEdge", "长边像素"),
                select(
                    "algorithm",
                    "插值算法",
                    json!([{"label":"高质量","value":"high"},{"label":"双线性","value":"bilinear"},{"label":"最近邻","value":"nearest"}])
                )
            ]),
        ),
        op("video.crop", "画面裁切", "video", "video", crop),
        op(
            "video.frame",
            "关键帧截取",
            "video",
            "image",
            json!([number("seconds", "截帧秒数")]),
        ),
        op("video.audio", "音视频分离", "video", "audio", json!([])),
    ];
    if team {
        return out;
    }
    out.push(op("image.describe","反推提示词","image","text",json!([select("modelOption","识图模型",json!([])),{"key":"prompt","label":"反推要求","type":"textarea"}])));
    for (kind, name) in [("image", "图片AI超分"), ("video", "视频AI超分")] {
        let mut presets = vec![];
        let mut formats = vec![];
        for mode in pricing::upscale_modes()
            .iter()
            .filter(|m| m["mediaType"] == kind)
        {
            let key = mode["mode"].as_str().unwrap_or_default();
            let label = match key {
                "precision" => "保真增强",
                "generative" => "细节重建",
                "transparent" => "透明图片",
                _ => key,
            };
            for value in mode["models"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                presets.push(
                    json!({"label":format!("{label} · {value}"),"value":format!("{key}|{value}")}),
                );
            }
            for value in mode["outputFormats"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                let entry = json!({"label":value.to_ascii_uppercase(),"value":value});
                if !formats.contains(&entry) {
                    formats.push(entry);
                }
            }
        }
        out.push(op(&format!("{kind}.ai-upscale"),name,kind,kind,json!([
            select("channelId","超分渠道",json!([])),select("preset","超分模型",Value::Array(presets)),
            {"key":"scale","label":"放大倍率","type":"number","min":1,"max":4},
            select("outputFormat","输出格式",Value::Array(formats))])));
    }
    out
}
