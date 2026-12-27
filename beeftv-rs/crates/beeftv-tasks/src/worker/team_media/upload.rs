//! 官方上传只把素材字节送到上传票据指定的位置。票据续传不会触发新一次生成。
use super::*;
use beeftv_providers::client::ProviderClientError;
use std::time::Duration;

struct Part {
    url: Url,
    headers: HeaderMap,
    range: std::ops::Range<usize>,
}

fn headers(v: &Value) -> Run<HeaderMap> {
    let mut headers = HeaderMap::new();
    if v.is_null() {
        return Ok(headers);
    }
    for (key, value) in v.as_object().ok_or_else(before)? {
        let name = HeaderName::from_bytes(key.as_bytes()).map_err(|_| before())?;
        if matches!(
            name.as_str(),
            "authorization"
                | "cookie"
                | "set-cookie"
                | "host"
                | "transfer-encoding"
                | "proxy-authorization"
                | "content-length"
                | "connection"
                | "x-goog-api-key"
                | "x-api-key"
                | "te"
                | "trailer"
                | "upgrade"
                | HEADER
        ) || name.as_str().starts_with("x-canvas-")
        {
            continue;
        }
        headers.insert(
            name,
            HeaderValue::from_str(value.as_str().ok_or_else(before)?).map_err(|_| before())?,
        );
    }
    Ok(headers)
}

fn retryable(status: u16) -> bool {
    matches!(status, 408 | 429 | 500..=599)
}

async fn pause(attempt: usize) {
    tokio::time::sleep(Duration::from_millis(250 << attempt.min(2))).await;
}

impl Client<'_> {
    fn upload_plan(&self, session: &Value, size: usize) -> Run<Vec<Part>> {
        let part = |v: &Value, range| -> Run<Part> {
            Ok(Part {
                url: self.link(field(v, "upload_url"))?,
                headers: headers(&v["required_headers"])?,
                range,
            })
        };
        let plan = &session["multipart"];
        if plan.is_null() {
            let verb = field(session, "upload_method");
            if !verb.is_empty() && !verb.eq_ignore_ascii_case("PUT") {
                return Err(before());
            }
            return Ok(vec![part(session, 0..size)?]);
        }
        let cap = plan["part_bytes"]
            .as_u64()
            .filter(|&n| n > 0)
            .ok_or_else(before)?;
        let parts = plan["parts"].as_array().ok_or_else(before)?;
        let mut out = Vec::new();
        let mut offset = 0usize;
        for (i, v) in parts.iter().enumerate() {
            let count = v["bytes"]
                .as_u64()
                .filter(|&n| n > 0 && n <= cap && n <= (size - offset) as u64)
                .ok_or_else(before)?;
            if v["number"] != i + 1
                || (i + 1 < parts.len() && count != cap)
                || (!v["received"].is_null() && !v["received"].is_boolean())
            {
                return Err(before());
            }
            let end = offset + count as usize;
            if v["received"] != true {
                out.push(part(v, offset..end)?);
            }
            offset = end;
        }
        if offset != size {
            return Err(before());
        }
        Ok(out)
    }

    // 只有明确未完成的票据才允许再次发送同一段。丢失 PUT 回执时先向控制面确认。
    async fn confirm_upload(&self, ticket: &Value) -> Run<Option<Value>> {
        for attempt in 0..4 {
            if attempt > 0 {
                pause(attempt - 1).await;
            }
            let Ok(res) = self
                .exchange("/media/uploads/complete", Some(ticket), None)
                .await
            else {
                continue;
            };
            if res.status().is_success() {
                return Self::read_json(res, 1 << 20).await.map(Some);
            }
            if res.status() == 400 {
                let v = Self::read_json(res, 1 << 20).await?;
                if matches!(
                    field(&v["error"], "code"),
                    "video_reference_upload_incomplete" | "media_upload_incomplete"
                ) {
                    return Ok(None);
                }
                return Err(before());
            }
            if !retryable(res.status().as_u16()) {
                return Err(before());
            }
        }
        Err(before())
    }

    async fn transfer(&self, ticket: &Value, mut session: Value, data: &[u8]) -> Run<Value> {
        let multipart = !session["multipart"].is_null();
        let chunk = session["multipart"]["part_bytes"].clone();
        let attempts = if multipart { 4 } else { 3 };
        for attempt in 0..attempts {
            if attempt > 0 {
                pause(attempt - 1).await;
                if multipart {
                    session = self.request("/media/uploads/resume", Some(ticket)).await?;
                    if session["ticket"] != ticket["ticket"]
                        || session["multipart"]["part_bytes"] != chunk
                    {
                        return Err(before());
                    }
                }
            }
            let plan = self.upload_plan(&session, data.len())?;
            let mut retry = false;
            for part in plan {
                let http = SafeHttpClient::from_env()
                    .and_then(|c| c.for_origin(part.url.as_str()))
                    .map_err(|_| before())?;
                match http
                    .put_object(&part.url, part.headers, data[part.range].to_vec().into())
                    .await
                {
                    Ok(r) if r.status().is_success() => continue,
                    Ok(r) if retryable(r.status().as_u16()) || multipart && r.status() == 403 => {}
                    Err(ProviderClientError::Http(e))
                        if e.is_timeout() || e.is_body() || e.is_request() => {}
                    _ => return Err(before()),
                }
                retry = true;
                break;
            }
            if !retry || !multipart {
                if let Some(value) = self.confirm_upload(ticket).await? {
                    return Ok(value);
                }
                if !retry {
                    return Err(before());
                }
            }
        }
        Err(before())
    }
    pub(super) async fn upload(&self, r: &ResourceRow, data: &[u8], proof: &str) -> Run<String> {
        self.upload_bytes(&r.kind, &r.mime_type, data, proof, false)
            .await
    }
    pub(super) async fn upload_bytes(
        &self,
        kind: &str,
        mime: &str,
        data: &[u8],
        proof: &str,
        require_mime: bool,
    ) -> Run<String> {
        let sha = format!("{:x}", Sha256::digest(data));
        if data.is_empty() || (!proof.is_empty() && proof != sha) {
            return Err(before());
        }
        let req = json!({"resumable":true,"kind":kind,"bytes":data.len(),"sha256":sha,"mime":mime});
        let session = self.request("/media/uploads", Some(&req)).await?;
        let number = field(&session, "ticket");
        if number.trim().is_empty() {
            return Err(before());
        }
        let ticket = json!({"ticket":number});
        let multipart = !session["multipart"].is_null();
        let result = self
            .transfer(&ticket, session, data)
            .await
            .and_then(|confirmed| {
                if confirmed["kind"] != kind
                    || confirmed["sha256"] != sha
                    || confirmed["bytes"] != data.len()
                    || (require_mime || confirmed.get("mime").is_some())
                        && !field(&confirmed, "mime").starts_with(&format!("{kind}/"))
                {
                    return Err(before());
                }
                Ok(self.link(field(&confirmed, "url"))?.to_string())
            });
        if result.is_err() && multipart {
            let _ = tokio::time::timeout(
                Duration::from_secs(5),
                self.request("/media/uploads/abort", Some(&ticket)),
            )
            .await;
        }
        result
    }
}
