use super::Kind;
use reqwest::{Method, Url};

impl Kind {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Poll => "poll",
            Self::Upload => "upload",
            Self::Download => "download",
            Self::Cancel => "cancel",
        }
    }
    fn fallback(self) -> &'static str {
        match self {
            Self::Create => "/http/create",
            Self::Poll => "/http/poll",
            Self::Upload => "/http/upload",
            Self::Download => "/http/download",
            Self::Cancel => "/http/cancel",
        }
    }
}

pub(super) fn method(m: &Method) -> &'static str {
    match *m {
        Method::POST => "POST",
        Method::GET => "GET",
        Method::HEAD => "HEAD",
        Method::PUT => "PUT",
        Method::DELETE => "DELETE",
        Method::PATCH => "PATCH",
        Method::OPTIONS => "OPTIONS",
        _ => "OTHER",
    }
}

// Match only known shapes. Even a familiar-looking route may have credentials
// in its prefix, model name, job identifier, signed suffix or query.
fn endpoint(path: &str) -> Option<(&'static str, &'static str)> {
    for &(suffix, format, name) in &[
        ("/chat/completions", "openai", "/v1/chat/completions"),
        ("/responses", "openai-response", "/v1/responses"),
        ("/messages", "claude", "/v1/messages"),
        (
            ":generateContent",
            "gemini",
            "/v1beta/models/{model}:generateContent",
        ),
        (
            ":streamGenerateContent",
            "gemini",
            "/v1beta/models/{model}:streamGenerateContent",
        ),
        ("/images/generations", "openai", "/v1/images/generations"),
        ("/images/edits", "openai", "/v1/images/edits"),
        ("/images/variations", "openai", "/v1/images/variations"),
        ("/audio/speech", "openai", "/v1/audio/speech"),
        (
            "/audio/transcriptions",
            "openai",
            "/v1/audio/transcriptions",
        ),
        ("/audio/translations", "openai", "/v1/audio/translations"),
        ("/video/generations", "openai", "/v1/video/generations"),
        ("/videos", "openai", "/v1/videos"),
        ("/models", "openai", "/v1/models"),
        (
            "/contents/generations/tasks",
            "ark",
            "/contents/generations/tasks",
        ),
        ("/media-upscale/tasks", "beeftv", "/v1/media-upscale/tasks"),
        ("/media/tasks", "beeftv", "/v1/media/tasks"),
        ("/media/uploads", "beeftv", "/v1/media/uploads"),
        (
            "/media/uploads/complete",
            "beeftv",
            "/v1/media/uploads/complete",
        ),
        (
            "/media/uploads/resume",
            "beeftv",
            "/v1/media/uploads/resume",
        ),
        ("/media/uploads/abort", "beeftv", "/v1/media/uploads/abort"),
    ] {
        if path.ends_with(suffix) {
            return Some((format, name));
        }
    }
    let (parent, _) = path.rsplit_once('/')?;
    if parent.ends_with("/media/tasks") {
        Some(("beeftv", "/v1/media/tasks/{id}"))
    } else if parent.ends_with("/media-upscale/tasks") {
        Some(("beeftv", "/v1/media-upscale/tasks/{id}"))
    } else if parent.ends_with("/video/generations") {
        Some(("openai", "/v1/video/generations/{id}"))
    } else if parent.ends_with("/videos") {
        Some(("openai", "/v1/videos/{id}"))
    } else if parent.ends_with("/contents/generations/tasks") {
        Some(("ark", "/contents/generations/tasks/{id}"))
    } else if path.ends_with("/content") {
        let (base, _) = parent.rsplit_once('/')?;
        if base.ends_with("/video/generations") {
            Some(("openai", "/v1/video/generations/{id}/content"))
        } else if base.ends_with("/videos") {
            Some(("openai", "/v1/videos/{id}/content"))
        } else {
            None
        }
    } else {
        None
    }
}

pub(super) fn classify(
    method: &Method,
    url: &Url,
    hint: Option<Kind>,
) -> (Kind, &'static str, &'static str) {
    let path = url.path().trim_end_matches('/');
    let route = endpoint(path).or_else(|| {
        url.query_pairs().find_map(|(key, action)| {
            if key != "Action" {
                return None;
            }
            match action.as_ref() {
                "GetAsset" => Some(("ark", "/ark/GetAsset")),
                "CreateAsset" => Some(("ark", "/ark/CreateAsset")),
                "CreateAssetGroup" => Some(("ark", "/ark/CreateAssetGroup")),
                _ => None,
            }
        })
    });
    let kind = hint.unwrap_or_else(|| match *method {
        Method::PUT => Kind::Upload,
        Method::DELETE => Kind::Cancel,
        _ if path.ends_with("/cancel") => Kind::Cancel,
        _ if route.is_some_and(|(_, name)| name.starts_with("/v1/media/uploads")) => Kind::Upload,
        Method::GET if path.ends_with("/content") || path.ends_with("/download") => Kind::Download,
        Method::GET | Method::HEAD => Kind::Poll,
        _ => Kind::Create,
    });
    let fallback = if matches!(kind, Kind::Upload | Kind::Download) {
        "object"
    } else {
        "custom"
    };
    let (format, template) = route.unwrap_or((fallback, kind.fallback()));
    (kind, format, template)
}
