//! 交易由已配对的官方账户受理。浏览器只接收核验过的单次跳转地址，不在宿主机启动程序。
use super::{
    ApiResult, AppState, Snapshot, State, Value, call, connection, device, get, json, ok,
    post, summary, unavailable,
};
use axum::{Json, http::header, middleware};
use beeftv_core::{AppError, Result};
use reqwest::Method;
use serde::Deserialize;
use std::path::Path;
use url::Url;

fn invalid() -> AppError {
    AppError::bad_request("请检查支付方式、金额和订单号")
}

fn decimal(s: &str, precision: usize) -> bool {
    let (a, b) = s.split_once('.').unwrap_or((s, "0"));
    s.len() <= 32
        && !a.is_empty()
        && !b.is_empty()
        && b.len() <= precision
        && a.bytes().chain(b.bytes()).all(|b| b.is_ascii_digit())
}

fn trade_no(s: &str) -> bool {
    (1..=128).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
}

fn launch_url(base: &str, raw: &str, trade: &str, key: &str) -> Option<String> {
    if raw.len() > 8192
        || raw.chars().any(|c| c.is_control() || c.is_whitespace())
        || raw.contains(key)
    {
        return None;
    }
    let u = Url::parse(raw).ok()?;
    let path = u.path();
    if u.origin() != Url::parse(base).ok()?.origin()
        || !u.username().is_empty()
        || u.password().is_some()
        || u.fragment().is_some()
        || !raw.starts_with(&format!("{base}{path}"))
        || !(path == "/api/payments/enterprise/topup-launch"
            || (base != connection::PRODUCTION && path == "/api/preview/checkout"))
    {
        return None;
    }
    let mut seen = false;
    for (k, v) in u.query_pairs() {
        if v.contains(key) || beeftv_core::model_config::credential_key(&k) {
            return None;
        }
        if k.eq_ignore_ascii_case("trade_no") {
            if seen || v != trade {
                return None;
            }
            seen = true;
        }
    }
    Some(u.into())
}

struct Wallet {
    state: Snapshot,
    cred: connection::Credential,
}

impl Wallet {
    fn open(dir: &Path) -> Result<Self> {
        let state = Snapshot::load(dir)?;
        if state.status == "connecting" {
            return Err(AppError::conflict("请等待算力目录同步完成"));
        }
        let cred = state.credential(dir)?;
        Ok(Self { state, cred })
    }

    async fn request(&mut self, dir: &Path, path: &str, body: Option<Value>) -> Result<Value> {
        let method = if body.is_some() {
            Method::POST
        } else {
            Method::GET
        };
        let (status, response) = call(
            &self.cred.base_url,
            method,
            path,
            Some(&self.cred.api_key),
            body,
        )
        .await?;
        let error = response["error"]["code"]
            .as_str()
            .or_else(|| response["error"].as_str());
        if status == 401 || (status == 403 && error == Some("desktop_token_required")) {
            Snapshot::empty("revoked").store(dir, self.state.revision)?;
            return Err(AppError::conflict("算力服务授权已失效，请重新连接"));
        }
        if status != 200 || response["success"] != true || !super::successful(&response) {
            let err = match status {
                400 | 422 => invalid(),
                403 => AppError::forbidden("当前算力账户未获充值权限"),
                404 => AppError::not_found("充值服务或订单不存在"),
                409 => AppError::conflict("订单状态已变化，请重新核对"),
                429 => AppError::new(429, "充值服务繁忙，请稍后重试"),
                503 | 504 => AppError::new(status, "充值服务暂时不可用，请稍后核对订单"),
                200 => AppError::bad_request("算力服务未接受该请求，请核对订单和充值资料"),
                _ => unavailable(),
            };
            return Err(err);
        }
        let data = &response["data"];
        if !data.is_object()
            || (!data["account_id"].is_null()
                && connection::identity(&data["account_id"]).as_deref()
                    != Some(&self.cred.account_id))
            || (!data["token_id"].is_null()
                && connection::identity(&data["token_id"]).as_deref() != Some(&self.cred.token_id))
        {
            return Err(unavailable());
        }
        let current = Snapshot::load(dir)?;
        if current.credential(dir)?.fingerprints().0 != self.cred.fingerprints().0 {
            return Err(AppError::conflict("算力连接已变更，请重新读取订单"));
        }
        Ok(data.clone())
    }

    fn balance(&mut self, dir: &Path, data: &Value, authoritative: bool) -> Result<Value> {
        let mut current = Snapshot::load(dir)?;
        if current.credential(dir)?.fingerprints().0 != self.cred.fingerprints().0 {
            return Err(AppError::conflict("算力连接已变更，请重新查询余额"));
        }
        // 较早发出的资料请求不能把已核账的余额覆盖回旧值。
        if (authoritative || current.revision == self.state.revision)
            && device::balance(&mut current, data)
        {
            current.store(dir, current.revision)?;
        }
        summary(dir, &current)
    }

    fn checked(&self, value: Value) -> ApiResult<Value> {
        if value.to_string().contains(&self.cred.api_key) {
            return Err(unavailable().into());
        }
        Ok(ok(value))
    }
}

fn numeric(v: &Value) -> Option<i64> {
    v.as_i64()
        .or_else(|| v.as_str()?.trim().parse().ok())
        .filter(|i| *i > 0)
}

fn options(raw: &Value) -> Result<Value> {
    if !raw["currency"].is_null() && raw["currency"] != "CNY" {
        return Err(unavailable());
    }
    let min = numeric(&raw["min_topup"]).unwrap_or(20);
    let max = numeric(&raw["max_topup"]).unwrap_or(100000);
    if min > max {
        return Err(unavailable());
    }
    let mut methods = Vec::new();
    for m in raw["pay_methods"].as_array().into_iter().flatten() {
        let kind = m["type"].as_str().unwrap_or("").trim().to_ascii_lowercase();
        let fallback = match kind.as_str() {
            "wxpay" => "微信支付",
            "alipay" => "支付宝",
            _ => continue,
        };
        let name = m["name"]
            .as_str()
            .map(str::trim)
            .filter(|s| {
                !s.is_empty()
                    && s.len() <= 80
                    && !s.contains("://")
                    && !s.chars().any(char::is_control)
            })
            .unwrap_or(fallback);
        let mut method = json!({"type":kind,"name":name});
        if let Some(n) = numeric(&m["min_topup"]) {
            method["minTopup"] = json!(n);
        }
        methods.push(method);
    }
    let mut amounts = raw["amount_options"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(numeric)
        .collect::<Vec<_>>();
    if amounts.is_empty() {
        amounts = vec![50, 100, 200, 500];
    }
    let tiers = raw["topup_bonus"]["tiers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|tier| {
            let limit = tier["threshold"].as_f64()?;
            let bonus = tier["bonus"].as_f64()?;
            (limit >= 0.0 && bonus >= 0.0)
                .then(|| json!({"threshold":tier["threshold"],"bonus":tier["bonus"]}))
        })
        .collect::<Vec<_>>();
    let mut view = json!({"currency":"CNY","minTopup":min,"maxTopup":max,"amountOptions":amounts,
        "enableOnlineTopup":raw["enable_online_topup"]==true && !methods.is_empty(),"payMethods":methods,
        "bonusEnabled":raw["topup_bonus"]["enabled"]==true && !tiers.is_empty(),"bonusTiers":tiers,"enableCardTopup":false});
    let card = &raw["card"];
    if raw["enable_card_topup"] == true && card.is_object() {
        let rate = card["usd_cny_rate"]
            .as_str()
            .filter(|v| decimal(v, 12))
            .ok_or_else(unavailable)?;
        let lo = numeric(&card["min_amount"]).ok_or_else(unavailable)?;
        let hi = numeric(&card["max_amount"]).ok_or_else(unavailable)?;
        if lo > hi || card["payment_currency"] != "USD" || card["credit_currency"] != "CNY" {
            return Err(unavailable());
        }
        view["enableCardTopup"] = json!(true);
        view["card"] = json!({"paymentCurrency":"USD","creditCurrency":"CNY","minAmount":lo,"maxAmount":hi,"usdCnyRate":rate});
    }
    Ok(view)
}

async fn info(State(s): State<AppState>) -> ApiResult<Value> {
    let dir = s.db.data_dir();
    let mut wallet = Wallet::open(dir)?;
    let data = wallet.request(dir, "/v1/beeftv/topup/info", None).await?;
    let mut view = options(&data)?;
    view["balanceCny"] = wallet.balance(dir, &data, false)?["balanceCny"].clone();
    wallet.checked(view)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Checkout {
    payment_method: String,
    amount: Option<i64>,
    amount_usd: Option<String>,
    trade_no: Option<String>,
}

impl Checkout {
    fn payload(&self) -> Result<Value> {
        let method = self.payment_method.as_str();
        if !matches!(method, "wxpay" | "alipay" | "card") {
            return Err(invalid());
        }
        let mut body = json!({"payment_method":method});
        match (
            self.trade_no.as_deref(),
            self.amount,
            self.amount_usd.as_deref(),
        ) {
            (Some(t), None, None) if trade_no(t) => body["trade_no"] = json!(t),
            (None, Some(n), None) if method != "card" && n > 0 => body["amount"] = json!(n),
            (None, None, Some(usd))
                if method == "card"
                    && decimal(usd, 2)
                    && usd.bytes().any(|b| b.is_ascii_digit() && b != b'0') =>
            {
                body["amount_usd"] = json!(usd)
            }
            _ => return Err(invalid()),
        }
        Ok(body)
    }
}

fn money(v: &Value, currency: &str) -> Result<Value> {
    let s = v["value"]
        .as_str()
        .filter(|s| decimal(s, 12))
        .ok_or_else(unavailable)?;
    if v["currency"] != currency {
        return Err(unavailable());
    }
    Ok(json!({"value":s,"currency":currency}))
}

async fn checkout(State(s): State<AppState>, Json(input): Json<Checkout>) -> ApiResult<Value> {
    let dir = s.db.data_dir();
    let body = input.payload()?;
    let mut wallet = Wallet::open(dir)?;
    let data = wallet
        .request(dir, "/v1/beeftv/topup/checkout", Some(body))
        .await?;
    let trade = data["trade_no"]
        .as_str()
        .filter(|t| trade_no(t))
        .ok_or_else(unavailable)?;
    if input
        .trade_no
        .as_deref()
        .is_some_and(|expected| expected != trade)
        || data["payment_method"] != input.payment_method
    {
        return Err(unavailable().into());
    }
    let currency = if input.payment_method == "card" {
        "USD"
    } else {
        "CNY"
    };
    let amount = money(&data["amount"], currency)?;
    let credit = money(&data["credit"], "CNY")?;
    let mut view = json!({"tradeNo":trade,"paymentMethod":input.payment_method,"amount":amount,"credit":credit,"opened":false});
    if let Some(fx) = data["fx_rate"].as_str().filter(|s| decimal(s, 12)) {
        view["fxRate"] = json!(fx);
    }
    let link = data["checkout_url"]
        .as_str()
        .and_then(|u| launch_url(&wallet.cred.base_url, u, trade, &wallet.cred.api_key));
    let matches_amount = |expected: &str| {
        fn normalize(s: &str) -> (&str, &str) {
            let (whole, frac) = s.split_once('.').unwrap_or((s, ""));
            (whole.trim_start_matches('0'), frac.trim_end_matches('0'))
        }
        normalize(expected) == normalize(amount["value"].as_str().unwrap_or_default())
    };
    if input
        .amount
        .is_some_and(|v| !matches_amount(&v.to_string()))
        || input.amount_usd.is_some_and(|v| !matches_amount(&v))
    {
        view["openError"] = json!("收银台金额与申请金额不一致，已阻止跳转，请核对订单");
    } else if let Some(url) = link {
        view["launchUrl"] = json!(url);
    } else {
        view["openError"] = json!("支付地址校验失败，请核对原订单后重试");
    }
    wallet.checked(view)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Order {
    trade_no: String,
}

async fn reconcile(State(s): State<AppState>, Json(order): Json<Order>) -> ApiResult<Value> {
    if !trade_no(&order.trade_no) {
        return Err(invalid().into());
    }
    let dir = s.db.data_dir();
    let mut wallet = Wallet::open(dir)?;
    let data = wallet
        .request(
            dir,
            "/v1/beeftv/topup/reconcile",
            Some(json!({"trade_no":order.trade_no})),
        )
        .await?;
    let status = data["status"]
        .as_str()
        .filter(|v| trade_no(v))
        .ok_or_else(unavailable)?;
    if !data["trade_no"].is_null() && data["trade_no"] != order.trade_no {
        return Err(unavailable().into());
    }
    let credited = data["credited"].as_bool().ok_or_else(unavailable)?;
    let settled = credited || data["settled"] == true;
    let state = wallet.balance(dir, &data, settled)?;
    let mut view = json!({"status":status,"credited":credited,"settled":settled,
        "balanceCny":state["balanceCny"],"connection":state});
    if let Some(after) = numeric(&data["retry_after"]) {
        view["retryAfter"] = json!(after);
    }
    if let Some(msg) = data["message"].as_str().filter(|v| {
        !v.is_empty()
            && v.len() <= 240
            && !v.contains("://")
            && !v.chars().any(char::is_control)
            && !v.contains(&wallet.cred.api_key)
    }) {
        view["message"] = json!(msg);
    }
    wallet.checked(view)
}

async fn open_wallet(State(s): State<AppState>) -> ApiResult<Value> {
    let wallet = Wallet::open(s.db.data_dir())?;
    wallet.checked(
        json!({"opened":false,"launchUrl":format!("{}/console/topup",wallet.cred.base_url)}),
    )
}

pub(super) fn routes() -> crate::ApiRoutes {
    crate::ApiRoutes::new()
        .route("/beeftv/connection/open-wallet", post(open_wallet))
        .route("/beeftv/connection/topup/info", get(info))
        .route("/beeftv/connection/topup/checkout", post(checkout))
        .route("/beeftv/connection/topup/reconcile", post(reconcile))
        .layer(middleware::map_response(
            |mut res: axum::response::Response| async move {
                res.headers_mut().insert(
                    header::CACHE_CONTROL,
                    header::HeaderValue::from_static("private, no-store"),
                );
                res
            },
        ))
}
