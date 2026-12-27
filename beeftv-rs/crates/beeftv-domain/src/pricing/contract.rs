//! Shared names and limits for validating and describing a rate table.
use super::Kind;

pub const MAX_REVISION: i64 = 9_007_199_254_740_991;
pub const MAX_ITEMS: usize = 1000;
pub const MAX_MODEL_BYTES: usize = 240;
pub const MAX_TOKENS: i64 = 1_000_000;
pub const MAX_PIXELS: i64 = 32768 * 32768;
pub const MAX_TAG_CHARS: usize = 40;
pub const VIDEO_OPTIONS: [&str; 5] = [
    "allowPortrait",
    "allowGenerateAudio",
    "allowImageReferences",
    "allowVideoReferences",
    "allowAudioReferences",
];
pub const FRAME_ROLES: [&str; 7] = [
    "first",
    "last",
    "middle",
    "first,last",
    "first,middle",
    "last,middle",
    "first,last,middle",
];
pub const VIDEO_REFERENCE_LIMIT: usize = 128;
pub const MAX_VIDEO_REFERENCES: i64 = 50;
pub const IMAGE_REFERENCE_LIMIT: usize = 15;
pub const IMAGE_ADVANCED_LIMIT: usize = 64;
pub const MAX_IMAGE_REFERENCES: i64 = 16;
pub const AUDIO_FORMATS: [&str; 5] = ["mp3", "wav", "aac", "opus", "flac"];
pub const AUDIO_OPTIONS: [&str; 3] = ["audioSpeed", "audioPitch", "audioVolume"];
pub const AUDIO_ADVANCED_LIMIT: usize = 128;
pub const MAX_AUDIO_REFERENCES: i64 = 16;
pub const ART_STAGES: [&str; 9] = [
    "analyze_art_scene",
    "review_art_composition",
    "review_art_color",
    "review_art_lighting",
    "review_art_structure",
    "aggregate_art_critique",
    "ground_art_critique_issues",
    "verify_art_critique",
    "generate_art_edit_prompts",
];
pub const ART_LIMITS: [(&str, i64); 3] = [
    ("maxRequestBytes", 1 << 20),
    ("maxImageBytes", 64 << 20),
    ("maxImagePixels", MAX_PIXELS),
];

const PRICE_MAX: i64 = 10_000_000;
const COST_MAX: i64 = 1_000_000_000_000;
const API_COST: (&str, i64, i64) = ("apiCostMicros", 0, COST_MAX);
const PER_CALL: (&str, i64, i64) = ("pointsPerCall", 0, PRICE_MAX);

impl Kind {
    /// Required price fields with their inclusive numeric bounds.
    pub const fn price_fields(self) -> &'static [(&'static str, i64, i64)] {
        match self {
            Self::Video => &[("pointsPerSecond", 0, PRICE_MAX), API_COST],
            Self::Image => &[("pointsPerImage", 0, PRICE_MAX), API_COST],
            Self::Audio => &[
                ("pointsPerThousand", 0, PRICE_MAX),
                ("apiCostMicrosPerThousand", 0, COST_MAX),
            ],
            Self::Text => &[PER_CALL],
            Self::Art => &[PER_CALL, API_COST],
            Self::Upscale => &[("pointsPerUnit", 0, PRICE_MAX), API_COST],
            Self::Transcription => &[("pointsPerMinute", 1, PRICE_MAX)],
        }
    }

    pub const fn format_versions(self) -> &'static [(&'static str, i64)] {
        match self {
            Self::Image => &[
                ("referencePricingVersion", 1),
                ("advancedPricingVersion", 1),
            ],
            Self::Video => &[("referencePricingVersion", 1)],
            Self::Audio => &[("advancedPricingVersion", 1)],
            _ => &[],
        }
    }
}
