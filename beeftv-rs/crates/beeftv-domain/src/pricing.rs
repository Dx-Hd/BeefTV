//! 个人估算和团队模型目录读取同一份、带修订号的积分设置。
mod catalog;
mod estimate;
mod normalize;
mod published;

pub use catalog::{Catalog, transcription_models};
pub use estimate::{Target, estimate, quote};
pub use normalize::{upscale_model_id, upscale_modes};
pub use published::reference_prices;

use beeftv_core::{AppError, Result};
use beeftv_db::{Database, DbError, repo};
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Video,
    Image,
    Audio,
    Text,
    Art,
    Upscale,
    Transcription,
}

impl Kind {
    pub const MEDIA: [Self; 3] = [Self::Image, Self::Video, Self::Audio];

    pub fn for_path(path: &str) -> Option<Self> {
        match path {
            "point-rates" => Some(Self::Video),
            "image-point-rates" => Some(Self::Image),
            "audio-point-rates" => Some(Self::Audio),
            "text-point-rates" => Some(Self::Text),
            "art-critique-point-rates" => Some(Self::Art),
            "upscale-point-rates" => Some(Self::Upscale),
            "transcription-point-rates" => Some(Self::Transcription),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Video => "video",
            Self::Image => "image",
            Self::Audio => "audio",
            Self::Text => "text",
            Self::Art => "art_critique",
            Self::Upscale => "upscale",
            Self::Transcription => "transcription",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Video => "generation_point_rates",
            Self::Image => "generation_image_point_rates",
            Self::Audio => "generation_audio_point_rates",
            Self::Text => "generation_text_point_rates",
            Self::Art => "generation_art_critique_point_rates",
            Self::Upscale => "generation_upscale_point_rates",
            Self::Transcription => "team_transcription_point_rates",
        }
    }

    fn document(self, revision: i64, items: Vec<Value>) -> Value {
        let mut v = json!({"revision": revision,"items":items});
        if matches!(self, Self::Image | Self::Video) {
            v["referencePricingVersion"] = json!(1);
        }
        if matches!(self, Self::Image | Self::Audio) {
            v["advancedPricingVersion"] = json!(1);
        }
        v
    }

    pub async fn load(self, db: &Database) -> Result<Value> {
        let Some(raw) = repo::get_system_setting(db.pool(), self.key())
            .await
            .map_err(AppError::internal)?
        else {
            return Ok(self.document(0, vec![]));
        };
        let data: Value = serde_json::from_str(&raw).map_err(AppError::internal)?;
        let (revision, rows) = normalize::rates(self, &data)
            .map_err(|_| AppError::conflict("已有积分费率格式异常，未覆盖原记录"))?;
        Ok(self.document(revision, rows))
    }

    pub async fn save(self, db: &Database, actor: &str, data: &Value) -> Result<Value> {
        if actor.trim().is_empty() {
            return Err(AppError::forbidden("缺少定价操作者"));
        }
        let (revision, rows) = normalize::rates(self, data)?;
        if revision >= 9_007_199_254_740_991 {
            return Err(AppError::bad_request("费率版本超限"));
        }
        let document = self.document(revision + 1, rows);
        repo::replace_setting_revision(
            db.pool(),
            self.key(),
            revision,
            &document.to_string(),
            actor,
        )
        .await
        .map_err(|e| match e {
            DbError::Conflict(message) => AppError::conflict(message),
            other => AppError::internal(other),
        })?;
        Ok(document)
    }

    pub async fn public_rates(self, db: &Database) -> Result<Value> {
        let mut rates = self.load(db).await?;
        let mut items = rates["items"].take();
        for item in items.as_array_mut().into_iter().flatten() {
            let base = item["pointsPerThousand"].clone();
            for group in ["referenceRates", "advancedRates"] {
                if let Some(rows) = item.get_mut(group).and_then(Value::as_array_mut) {
                    for row in rows {
                        if row["samePrice"] == true {
                            row["pointsPerThousand"] = base.clone();
                        }
                        if let Some(obj) = row.as_object_mut() {
                            obj.retain(|key, _| !key.starts_with("apiCost") && key != "samePrice");
                        }
                    }
                }
            }
            if let Some(obj) = item.as_object_mut() {
                obj.retain(|key, _| !key.starts_with("apiCost"));
            }
        }
        Ok(items)
    }
}
