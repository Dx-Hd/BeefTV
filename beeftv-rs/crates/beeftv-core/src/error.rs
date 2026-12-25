use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;
use thiserror::Error;

pub const CODE_OK: i32 = 0;
pub const INTERNAL_ERROR_MESSAGE: &str = "系统处理失败，请稍后重试";

/// 与原 Go 后端 `app.ErrorReason` 及 `openapi.yaml` 保持 1:1 兼容的机器可读错误原因。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorReason {
    BadRequest,
    Unauthorized,
    Forbidden,
    NotFound,
    Conflict,
    Gone,
    PayloadTooLarge,
    UnprocessableEntity,
    TooManyRequests,
    InternalError,
    BadGateway,
    ServiceUnavailable,
    GatewayTimeout,
    #[serde(untagged)]
    Custom(String),
}

impl ErrorReason {
    pub fn from_status(status: u16) -> Self {
        match status {
            400 => Self::BadRequest,
            401 => Self::Unauthorized,
            403 => Self::Forbidden,
            404 => Self::NotFound,
            409 => Self::Conflict,
            410 => Self::Gone,
            413 => Self::PayloadTooLarge,
            422 => Self::UnprocessableEntity,
            429 => Self::TooManyRequests,
            502 => Self::BadGateway,
            503 => Self::ServiceUnavailable,
            504 => Self::GatewayTimeout,
            _ => Self::InternalError,
        }
    }
}

/// 与原 Go 后端 `handler/response.go` 完全一致的统一业务信封：
/// `{ "code": 0, "data": T, "msg": "ok" }`
/// 失败时包含 `reason`，按需包含 `details`。
#[derive(Debug, Clone, Serialize)]
pub struct ApiEnvelope<T: Serialize> {
    pub code: i32,
    pub data: Option<T>,
    pub msg: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<ErrorReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<BTreeMap<String, Value>>,
}

impl<T: Serialize> ApiEnvelope<T> {
    pub fn ok(data: T) -> Self {
        Self {
            code: CODE_OK,
            data: Some(data),
            msg: "ok".to_string(),
            reason: None,
            details: None,
        }
    }
}

impl ApiEnvelope<Value> {
    pub fn error(
        code: i32,
        reason: ErrorReason,
        msg: impl Into<String>,
        details: Option<BTreeMap<String, Value>>,
    ) -> Self {
        Self {
            code,
            data: None,
            msg: msg.into(),
            reason: Some(reason),
            details,
        }
    }
}

/// 领域与服务层统一错误类型。
/// 5xx 错误对外响应时强制脱敏，绝不透传底层未分类错误信息。
#[derive(Debug, Error)]
#[error("{message}")]
pub struct AppError {
    pub status: u16,
    pub code: i32,
    pub reason: ErrorReason,
    pub message: String,
    pub details: Option<BTreeMap<String, Value>>,
    #[source]
    pub cause: Option<Box<dyn std::error::Error + Send + Sync>>,
}

impl AppError {
    pub fn new(status: u16, message: impl Into<String>) -> Self {
        Self {
            status,
            code: i32::from(status),
            reason: ErrorReason::from_status(status),
            message: message.into(),
            details: None,
            cause: None,
        }
    }

    pub fn with_code(mut self, code: i32) -> Self {
        self.code = code;
        self
    }

    pub fn with_reason(mut self, reason: ErrorReason) -> Self {
        self.reason = reason;
        self
    }

    pub fn with_details(mut self, details: BTreeMap<String, Value>) -> Self {
        self.details = Some(details);
        self
    }

    pub fn with_cause<E>(mut self, cause: E) -> Self
    where
        E: std::error::Error + Send + Sync + 'static,
    {
        self.cause = Some(Box::new(cause));
        self
    }

    pub fn bad_request(msg: impl Into<String>) -> Self {
        Self::new(400, msg)
    }

    pub fn unauthorized(msg: impl Into<String>) -> Self {
        Self::new(401, msg)
    }

    pub fn forbidden(msg: impl Into<String>) -> Self {
        Self::new(403, msg)
    }

    pub fn not_found(msg: impl Into<String>) -> Self {
        Self::new(404, msg)
    }

    pub fn conflict(msg: impl Into<String>) -> Self {
        Self::new(409, msg)
    }

    pub fn internal<E>(cause: E) -> Self
    where
        E: std::error::Error + Send + Sync + 'static,
    {
        Self::new(500, INTERNAL_ERROR_MESSAGE).with_cause(cause)
    }

    /// 投影为可安全返回给客户端的错误消息（复刻 `safeInternalErrorMessage`）。
    pub fn public_message(&self) -> &str {
        let trimmed = self.message.trim();
        if self.status >= 500 || trimmed.is_empty() {
            match self.status {
                502 => "上游服务暂时不可用，请稍后重试",
                503 => "服务暂时不可用，请稍后重试",
                504 => "上游服务响应超时，请稍后重试",
                _ => INTERNAL_ERROR_MESSAGE,
            }
        } else {
            trimmed
        }
    }

    pub fn to_envelope(&self) -> ApiEnvelope<Value> {
        ApiEnvelope::error(
            self.code,
            self.reason.clone(),
            self.public_message(),
            self.details.clone(),
        )
    }
}

pub type Result<T> = std::result::Result<T, AppError>;
