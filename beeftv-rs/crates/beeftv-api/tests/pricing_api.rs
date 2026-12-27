mod support;

use axum::{
    Router,
    http::{Method, StatusCode},
};
use serde_json::{Value, json};
use support::{account_app, create_team, register, request, team_app};

async fn api(app: &Router, token: &str, method: Method, path: &str, body: Value) -> Value {
    let (status, reply) =
        request(app, method, path, token, (!body.is_null()).then_some(body)).await;
    assert_eq!(status, StatusCode::OK, "{path}: {reply}");
    assert_eq!(reply["code"], 0);
    reply["data"].clone()
}
async fn get(app: &Router, token: &str, path: &str) -> Value {
    api(app, token, Method::GET, path, Value::Null).await
}
async fn put(app: &Router, token: &str, kind: &str, items: Value) -> Value {
    api(
        app,
        token,
        Method::PUT,
        &format!("/api/system-config/settings/{kind}"),
        json!({"revision":0,"items":items}),
    )
    .await
}
fn image() -> Value {
    json!({"modelKey":"studio::still","size":"1024X1024","quality":"HIGH","pointsPerImage":5,"apiCostMicros":125,
           "allowReferenceImage":true,"referenceRates":[{"referenceImages":2,"pointsPerImage":9,"apiCostMicros":61}],
           "advancedRates":[{"referenceImages":1,"hasMask":true,"transparentBackground":false,"pointsPerImage":11,"apiCostMicros":42}]})
}
fn video() -> Value {
    json!({"modelKey":"studio::motion","resolution":"720","pointsPerSecond":3,"apiCostMicros":120,"allowPortrait":true,
           "referenceRates":[{"referenceImages":1,"referenceVideos":0,"referenceAudios":0,"generateAudio":true,"pointsPerSecond":8,"apiCostMicros":8}]})
}
fn audio() -> Value {
    json!({"modelKey":"studio::voice","voice":"v1","format":"WAV","pointsPerThousand":501,"apiCostMicrosPerThousand":110,
           "advancedRates":[{"audioSpeed":"1.50","audioPitch":"0","audioVolume":"1","referenceAudios":1,"samePrice":true}]})
}

#[tokio::test]
async fn pricing_permission_only_exposes_the_catalog_and_prices_until_revocation() {
    let (app, admin) = account_app().await;
    let editor = register(&app, "pricing-only").await;
    let id = get(&app, &editor, "/api/team/account/me").await["user"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let grant = format!("/api/team/account/system-permissions/{id}");
    let catalog = "/api/system-config/workspace/model-config";
    let rates = "/api/system-config/settings/image-point-rates";
    let cfg = json!({"expectedRevision":1,"config":{"channels":[{
        "id":"studio","baseUrl":"https://catalog.example.test","apiKey":"pricing-fixture",
        "enabled":true,"models":["still"],"modelProfiles":[{"model":"still","capability":"image","protocol":"openai-image"}]
    }]}});
    api(&app, &admin, Method::PUT, catalog, cfg.clone()).await;
    api(
        &app,
        &admin,
        Method::PUT,
        &grant,
        json!({"permissions":["points"]}),
    )
    .await;
    let directory = get(&app, &editor, catalog).await;
    let channel = &directory["config"]["channels"][0];
    assert_eq!(channel["id"], "studio");
    assert_eq!(channel["models"][0], "still");
    for key in ["apiKey", "hasApiKey", "baseUrl", "headers"] {
        assert!(channel.get(key).is_none(), "{key}");
    }
    assert!(!directory.to_string().contains("pricing-fixture"));
    assert_eq!(
        request(&app, Method::PUT, catalog, &editor, Some(cfg))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    put(&app, &editor, "image-point-rates", json!([image()])).await;
    assert_eq!(
        get(&app, &editor, "/api/settings/image-point-rates").await["revision"],
        1
    );
    api(&app, &admin, Method::PUT, &grant, json!({"permissions":[]})).await;
    for path in [catalog, rates, "/api/settings/image-point-rates"] {
        assert_eq!(
            request(&app, Method::GET, path, &editor, None).await.0,
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(
        request(
            &app,
            Method::PUT,
            rates,
            &editor,
            Some(json!({"revision":1,"items":[]}))
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(get(&app, &admin, rates).await["revision"], 1);
}

#[tokio::test]
async fn versioned_rates_are_atomic_and_do_not_leak_costs_to_members() {
    let (app, owner) = account_app().await;
    let guest = register(&app, "pay-reader").await;
    let member = create_team(&app, &owner, "Pricing").await;
    let path = "/api/settings/image-point-rates";
    for token in [&guest, &member] {
        assert!(matches!(
            request(&app, Method::GET, path, token, None).await.0,
            StatusCode::FORBIDDEN | StatusCode::UNAUTHORIZED
        ));
    }
    let initial = get(&app, &owner, path).await;
    assert_eq!(initial["revision"], 0);
    let body = json!({"revision":0,"items":[image()]});
    let (one, two) = tokio::join!(
        request(&app, Method::PUT, path, &owner, Some(body.clone())),
        request(
            &app,
            Method::PUT,
            "/api/system-config/settings/image-point-rates",
            &owner,
            Some(body)
        )
    );
    let mut statuses = [one.0, two.0];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::CONFLICT]);
    let saved = get(&app, &owner, path).await;
    assert_eq!(saved["revision"], 1);
    assert_eq!(saved["items"][0]["size"], "1024x1024");
    assert_eq!(saved["items"][0]["quality"], "high");
    let public = get(&app, &member, "/api/team/image-point-rates").await;
    assert_eq!(public[0]["referenceRates"][0]["pointsPerImage"], 9);
    assert!(!public.to_string().contains("apiCost"));
    for invalid in [
        json!({"revision":1,"items":[image(),image()]}),
        json!({"revision":1,"items":[{"pointsPerImage":1}]}),
        json!({"revision":1}),
        json!({"items":[]}),
    ] {
        assert_eq!(
            request(&app, Method::PUT, path, &owner, Some(invalid))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(get(&app, &owner, path).await, saved);
    let more = api(
        &app,
        &owner,
        Method::PUT,
        path,
        json!({"revision":1,"items":[]}),
    )
    .await;
    assert_eq!(more["revision"], 2);
    assert_eq!(
        get(&app, &member, "/api/team/image-point-rates").await,
        json!([])
    );
    let modes = get(
        &app,
        &owner,
        "/api/system-config/media-upscale/capabilities",
    )
    .await;
    let first = modes["modes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["mediaType"] == "image" && m["mode"] == "precision")
        .unwrap();
    assert!(first["models"][0].is_string());
    for (key, row) in [
        (
            "art-critique-point-rates",
            json!({"modelKey":"studio::critic","stage":"review_art_color","pointsPerCall":5,"apiCostMicros":10,"maxOutputTokens":800,"maxRequestBytes":1000,"maxImageBytes":4096,"maxImagePixels":16384}),
        ),
        (
            "transcription-point-rates",
            json!({"modelId":"asr","pointsPerMinute":4}),
        ),
        (
            "upscale-point-rates",
            json!({"model":first["models"][0],"mode":"precision","mediaType":"image","outputFormat":"png","scale":2,"maxSourcePixels":4096,"pointsPerUnit":4,"apiCostMicros":11}),
        ),
    ] {
        let doc = put(&app, &owner, key, json!([row])).await;
        assert_eq!(doc["revision"], 1);
        assert_eq!(
            doc,
            get(&app, &owner, &format!("/api/settings/{key}")).await
        );
    }
}

#[tokio::test]
async fn estimates_round_per_request_and_keep_unpriced_items_distinct_from_free() {
    let (app, owner) = account_app().await;
    let member = create_team(&app, &owner, "Estimating").await;
    let guest = register(&app, "guest-preview").await;
    put(&app, &owner, "point-rates", json!([video()])).await;
    put(&app, &owner, "image-point-rates", json!([image()])).await;
    put(&app, &owner, "audio-point-rates", json!([audio()])).await;
    let voice = get(&app, &member, "/api/team/audio-point-rates").await;
    assert!(!voice.to_string().contains("apiCost"));
    assert_eq!(voice[0]["advancedRates"][0]["pointsPerThousand"], 501);
    let targets = json!({"targets":[
        {"kind":"video","modelKey":"studio::motion","parameters":{"vquality":"720p","seconds":"1.5","size":"9:16"}},
        {"kind":"video","modelKey":"studio::motion","referenceImages":1,"parameters":{"vquality":"720p","seconds":"1.5","size":"16:9","generateAudio":"true"}},
        {"kind":"image","modelKey":"studio::still","referenceImages":2,"parameters":{"size":"1024x1024","quality":"high"}},
        {"kind":"image","modelKey":"studio::still","referenceImages":1,"hasMask":true,"parameters":{"size":"1024x1024","quality":"high"}},
        {"kind":"audio","modelKey":"studio::voice","text":"中😀","referenceAudios":1,"parameters":{"audioVoice":"v1","audioFormat":"wav","audioSpeed":"1.5"}},
        {"kind":"image","modelKey":"studio::still","referenceImages":5,"parameters":{"size":"1024x1024","quality":"high"}},
        {"kind":"video","modelKey":"studio::missing"}
    ]});
    for (url, token) in [
        ("/api/team/points/estimate", &member),
        ("/api/points/estimate", &guest),
    ] {
        let result = api(&app, token, Method::POST, url, targets.clone()).await;
        assert_eq!(result["summary"]["amount"], 39, "{result}");
        assert_eq!(result["summary"]["unknown"], 2);
        assert_eq!(result["summary"]["priced"], 5);
        assert_eq!(result["items"][5]["amount"], Value::Null);
        assert_eq!(result["items"][4]["amount"], 2);
        assert!(!result.to_string().contains("apiCost"));
        assert_eq!(
            request(
                &app,
                Method::POST,
                url,
                token,
                Some(json!({"targets":[{"referenceImages":-1}]}))
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
    }
    let events = get(&app, &member, "/api/team/points").await;
    assert_eq!(events["account"]["balance"], 0);
}

#[tokio::test]
async fn catalogs_require_a_real_channel_matching_model_and_rate_and_never_expose_private_settings()
{
    let (app, owner) = account_app().await;
    let member = create_team(&app, &owner, "Studio").await;
    let managed = "/api/system-config/workspace/model-config";
    let private = "/api/workspace/model-config";
    let channels = json!([{
    "id":"studio","baseUrl":"https://api.example.test","enabled":true,"apiKey":"only-in-test",
    "models":["motion","still","script","no-price"],
    "modelProfiles":[
      {"model":"motion","capability":"video","protocol":"newapi","displayName":"运动",
       "videoPricing":{"mode":"seconds","rates":{"720p":{"output":0.5}}}},
      {"model":"still","capability":"image","protocol":"openai-image"},
      {"model":"script","capability":"text","protocol":"chat-completion"},
      {"model":"no-price","capability":"image","protocol":"openai-image"}
    ]}]);
    let config = json!({"expectedRevision":1,"config":{"channels":channels}});
    api(&app, &owner, Method::PUT, private, config.clone()).await;
    put(&app, &owner, "point-rates", json!([video()])).await;
    put(
        &app,
        &owner,
        "text-point-rates",
        json!([{"modelKey":"studio::script","maxOutputTokens":500,"pointsPerCall":3}]),
    )
    .await;
    assert_eq!(
        get(&app, &member, "/api/team/models").await["models"],
        json!([])
    );
    api(&app, &owner, Method::PUT, managed, config).await;
    let media = get(&app, &member, "/api/team/models").await;
    assert_eq!(media["models"].as_array().unwrap().len(), 1);
    assert_eq!(media["models"][0]["displayName"], "运动");
    for field in [
        "apiKey",
        "apiCost",
        "baseUrl",
        "only-in-test",
        "videoPricing",
    ] {
        assert!(!media.to_string().contains(field))
    }
    let text = get(&app, &member, "/api/team/text-models").await;
    assert_eq!(text["models"][0]["maxOutputTokens"], 500);
    assert_eq!(text["models"][0]["rateRevision"], 1);
    assert_eq!(text["models"][0]["configRevision"], 2);
    let quote=api(&app,&owner,Method::POST,"/api/system-config/settings/catalog-price-reference",json!({"targets":[
        {"kind":"video","modelKey":"studio::motion","parameters":{"vquality":"720p","seconds":"1.5"}},
        {"kind":"image","modelKey":"studio::still"}
    ]})).await;
    assert_eq!(quote["summary"]["amount"], 0.75);
    assert_eq!(quote["summary"]["unknown"], 1);
    let mut saved = get(&app, &owner, managed).await;
    saved["config"]["channels"][0]["enabled"] = json!(false);
    api(
        &app,
        &owner,
        Method::PUT,
        managed,
        json!({"expectedRevision":2,"config":saved["config"]}),
    )
    .await;
    assert_eq!(
        get(&app, &member, "/api/team/models").await["models"],
        json!([])
    );
    assert_eq!(
        get(&app, &member, "/api/team/text-models").await["models"],
        json!([])
    );
    assert!(get(&app, &owner, private).await["config"]["channels"][0]["enabled"] == true);
}

#[tokio::test]
async fn member_cannot_substitute_team_and_sees_supported_generation_modes() {
    let (app, member) = team_app().await;
    assert_eq!(
        request(
            &app,
            Method::GET,
            "/api/team/models?teamId=other",
            &member,
            None
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let caps = get(&app, &member, "/api/team/generation/capabilities").await;
    assert_eq!(
        caps,
        json!({"batch":true,"advancedImage":true,"advancedAudio":true})
    );
}
