use super::*;

pub(super) fn serve(origin: &str, method: Method, path: &str, input: &Value) -> Response {
    let data = match (method, path) {
        (Method::GET, "/v1/beeftv/topup/info") => json!({
            "currency":"CNY","balance_cny":"11.50","quota":12,"enable_online_topup":true,"min_topup":10,
            "amount_options":[20,50],"pay_methods":[{"type":"alipay","min_topup":"20"},{"type":"internal"},{"type":"wxpay"}],
            "topup_bonus":{"enabled":true,"tiers":[{"threshold":50,"bonus":2,"private":KEY}]},
            "enable_card_topup":true,"card":{"payment_currency":"USD","credit_currency":"CNY","min_amount":1,"max_amount":500,"usd_cny_rate":"7.12"}
        }),
        (Method::POST, "/v1/beeftv/topup/checkout") => {
            let card = input["payment_method"] == "card";
            let trade = if let Some(no) = input["trade_no"].as_str() {
                assert!(input["amount_usd"].is_null() && input["amount"].is_null());
                no
            } else if card {
                assert_eq!(input["amount_usd"], "10.00");
                "card-1"
            } else {
                assert_eq!(input["amount"], 50);
                "wx-1"
            };
            let link = match trade {
                "wrong-host" => ERROR_URL.to_owned(),
                "wrong-trade" => {
                    format!("{origin}/api/payments/enterprise/topup-launch?trade_no=other")
                }
                "wrong-path" => format!("{origin}/redirect"),
                "leak" => format!("{origin}/api/payments/enterprise/topup-launch?api_key={KEY}"),
                _ => format!(
                    "{origin}/api/payments/enterprise/topup-launch?trade_no={trade}&sig=abc"
                ),
            };
            json!({"trade_no":trade,"payment_method":input["payment_method"],"checkout_url":link,
                "amount":{"currency":if card{"USD"}else{"CNY"},"value":if card{"10.00"}else{"50.00"}},
                "credit":{"currency":"CNY","value":if card{"71.20"}else{"52.00"}},"fx_rate":"7.12"})
        }
        (Method::POST, "/v1/beeftv/topup/reconcile") => match input["trade_no"].as_str().unwrap() {
            "other-account" => {
                json!({"account_id":98,"status":"success","settled":true,"credited":true,"quota":0})
            }
            "pending" => json!({"status":"pending","retry_after":3,"credited":false}),
            "failed" => {
                return (
                    StatusCode::BAD_GATEWAY,
                    Json(json!({"error":KEY,"message":ERROR_URL})),
                )
                    .into_response();
            }
            "expired" => json!({"status":"expired","credited":false,"settled":false}),
            _ => {
                json!({"status":"success","credited":false,"settled":true,"balance_cny":"63.50","quota":123})
            }
        },
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    Json(json!({"success":true,"data":data})).into_response()
}

async fn request(app: &Router, path: &str, data: Value, status: u16) -> Value {
    let get = data.is_null();
    let req = Request::builder()
        .uri(format!("/beeftv/connection/{path}"))
        .method(if get { "GET" } else { "POST" })
        .header(CONTENT_TYPE, "application/json")
        .body(if get {
            Body::empty()
        } else {
            Body::from(data.to_string())
        })
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), status, "{path}");
    assert_eq!(res.headers()["cache-control"], "private, no-store");
    let bytes = to_bytes(res.into_body(), 1 << 20).await.unwrap();
    no_secrets(std::str::from_utf8(&bytes).unwrap());
    let v: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(v["code"] == 0, status == 200);
    v["data"].clone()
}

pub(super) async fn verify(dir: &Path, origin: &str, other: &Router) {
    let state = test_state(dir).await;
    let app = routes().with_state(state.clone());
    request(other, "topup/info", Value::Null, 409).await;
    let open = request(&app, "open-wallet", json!({}), 200).await;
    assert_eq!(open["opened"], false);
    assert_eq!(open["launchUrl"], format!("{origin}/console/topup"));
    let info = request(&app, "topup/info", Value::Null, 200).await;
    assert_eq!(info["balanceCny"], "11.50");
    assert_eq!(info["payMethods"].as_array().unwrap().len(), 2);
    assert_eq!(info["payMethods"][0]["minTopup"], 20);
    assert_eq!(info["bonusTiers"], json!([{"threshold":50,"bonus":2}]));
    assert_eq!(info["card"]["usdCnyRate"], "7.12");
    for bad in [
        json!({"paymentMethod":"other","amount":50}),
        json!({"paymentMethod":"alipay","amount":-1}),
        json!({"paymentMethod":"card","amountUsd":"1e9"}),
        json!({"paymentMethod":"card","amountUsd":"0.00"}),
        json!({"paymentMethod":"wxpay","tradeNo":"first","amount":50}),
    ] {
        request(&app, "topup/checkout", bad, 400).await;
    }
    for input in [
        json!({"paymentMethod":"wxpay","amount":50}),
        json!({"paymentMethod":"card","amountUsd":"10.00"}),
        json!({"paymentMethod":"alipay","tradeNo":"resume"}),
    ] {
        let order = request(&app, "topup/checkout", input, 200).await;
        assert!(
            order["launchUrl"]
                .as_str()
                .unwrap()
                .starts_with(&format!("{origin}/api/payments/enterprise/topup-launch?"))
        );
        assert!(order["tradeNo"].is_string());
    }
    for trade in ["wrong-host", "wrong-trade", "wrong-path", "leak"] {
        let blocked = request(
            &app,
            "topup/checkout",
            json!({"paymentMethod":"alipay","tradeNo":trade}),
            200,
        )
        .await;
        assert_eq!(blocked["tradeNo"], trade);
        assert!(blocked["launchUrl"].is_null() && blocked["openError"].is_string());
    }
    request(
        &app,
        "topup/reconcile",
        json!({"tradeNo":"other-account"}),
        502,
    )
    .await;
    request(&app, "topup/reconcile", json!({"tradeNo":"failed"}), 502).await;
    let pending = request(&app, "topup/reconcile", json!({"tradeNo":"pending"}), 200).await;
    assert_eq!(pending["retryAfter"], 3);
    assert_eq!(pending["balanceCny"], "11.50");
    assert_eq!(pending["settled"], false);
    for _ in 0..2 {
        let paid = request(&app, "topup/reconcile", json!({"tradeNo":"wx-1"}), 200).await;
        assert_eq!(paid["connection"]["balanceCny"], "63.50");
        assert_eq!(paid["settled"], true);
        assert_eq!(paid["credited"], false);
    }
    assert_eq!(Snapshot::load(dir).unwrap().balance_cny, "63.50");
    state.worker.shutdown();
}
