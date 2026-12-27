#[allow(dead_code)]
mod support;

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode},
};
use serde_json::{Value, json};
use support::{account_app, create_team, request, workspace};
use tower::ServiceExt;

async fn document(app: &Router) -> Value {
    let res = app
        .clone()
        .oneshot(
            Request::get("/api/openapi.yaml")
                .header("x-request-id", "ignore-this-id")
                .header("x-canvas-trace-id", "test.mode-1:ok")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert!(
        res.headers()["x-request-id"]
            .to_str()
            .unwrap()
            .starts_with("req-")
    );
    assert_eq!(res.headers()["x-canvas-trace-id"], "test.mode-1:ok");
    let bytes = to_bytes(res.into_body(), 2 << 20).await.unwrap();
    let doc: Value = serde_yaml_ng::from_slice(&bytes).unwrap();
    assert_eq!(doc["openapi"], "3.0.3");
    assert_eq!(doc["servers"][0]["url"], "/api");
    doc
}

fn resolve<'a>(doc: &'a Value, v: &'a Value) -> &'a Value {
    match v["$ref"].as_str() {
        Some(ptr) => {
            assert_eq!(
                v.as_object().unwrap().len(),
                1,
                "OpenAPI 3.0 ignores siblings of {ptr}"
            );
            doc.pointer(ptr.strip_prefix('#').unwrap())
                .unwrap_or_else(|| panic!("unresolved reference {ptr}"))
        }
        None => v,
    }
}

fn data_schema<'a>(doc: &'a Value, op: &'a Value) -> &'a Value {
    let result = resolve(doc, &op["responses"]["200"]);
    resolve(
        doc,
        &result["content"]["application/json"]["schema"]["properties"]["data"],
    )
}

async fn call(app: &Router, token: &str, method: Method, path: &str, body: Option<Value>) -> Value {
    let (status, res) = request(app, method, &format!("/api{path}"), token, body).await;
    assert_eq!(status, StatusCode::OK, "{path} {res}");
    assert_eq!(res["code"], 0);
    res["data"].clone()
}

fn cases(mode: &Value) -> [(&'static str, Value); 7] {
    [
        (
            "point-rates",
            json!({"modelKey":"studio::motion","resolution":"720p","pointsPerSecond":3,"apiCostMicros":120,"allowPortrait":true,
            "referenceRates":[{"referenceImages":1,"referenceVideos":0,"referenceAudios":0,"generateAudio":true,
                "frameRoles":"first","operation":"image_to_video","pointsPerSecond":8,"apiCostMicros":8}]}),
        ),
        (
            "image-point-rates",
            json!({"modelKey":"studio::still","size":"1024x1024","quality":"high","pointsPerImage":5,
            "apiCostMicros":125,"allowReferenceImage":true,"referenceRates":[{"referenceImages":2,"pointsPerImage":9,"apiCostMicros":61}],
            "advancedRates":[{"referenceImages":1,"hasMask":true,"transparentBackground":false,"pointsPerImage":11,"apiCostMicros":42}]}),
        ),
        (
            "audio-point-rates",
            json!({"modelKey":"studio::voice","voice":"v1","format":"wav","pointsPerThousand":501,
            "apiCostMicrosPerThousand":110,"advancedRates":[
                {"referenceAudios":1,"audioSpeed":"1.5","audioPitch":"0","audioVolume":"1","samePrice":true},
                {"referenceAudios":0,"audioSpeed":"1","audioPitch":"-1","audioVolume":"1","samePrice":false,
                 "pointsPerThousand":500,"apiCostMicrosPerThousand":100}]}),
        ),
        (
            "text-point-rates",
            json!({"modelKey":"studio::script","maxOutputTokens":500,"pointsPerCall":3}),
        ),
        (
            "art-critique-point-rates",
            json!({"modelKey":"studio::critic","stage":"review_art_color","pointsPerCall":5,
            "apiCostMicros":10,"maxOutputTokens":800,"maxRequestBytes":1000,"maxImageBytes":4096,"maxImagePixels":16384}),
        ),
        (
            "transcription-point-rates",
            json!({"modelId":"asr","pointsPerMinute":4}),
        ),
        (
            "upscale-point-rates",
            json!({"model":mode["models"][0],"mode":mode["mode"],"mediaType":mode["mediaType"],
            "outputFormat":mode["outputFormats"][0],"scale":mode["scales"][0],"maxSourcePixels":4096,"pointsPerUnit":4,"apiCostMicros":11}),
        ),
    ]
}

fn check_fields(doc: &Value, schema: &Value, value: &Value) {
    let schema = resolve(doc, schema);
    if let Some(required) = schema["required"].as_array() {
        for field in required {
            assert!(
                value.get(field.as_str().unwrap()).is_some(),
                "missing {field} in {value}"
            );
        }
    }
    if let Some(options) = schema["enum"].as_array() {
        assert!(options.contains(value), "{options:?} missing {value}");
    }
    match schema["type"].as_str().unwrap_or_default() {
        "object" => {
            for (key, v) in value.as_object().unwrap() {
                let field = &schema["properties"][key];
                assert!(field.is_object(), "no schema for {key} in {value}");
                check_fields(doc, field, v);
            }
        }
        "array" => {
            for v in value.as_array().unwrap() {
                check_fields(doc, &schema["items"], v);
            }
        }
        "integer" => {
            let n = value.as_i64().unwrap();
            assert!(n >= schema["minimum"].as_i64().unwrap_or(i64::MIN));
            assert!(n <= schema["maximum"].as_i64().unwrap_or(i64::MAX));
        }
        "boolean" => assert!(value.is_boolean()),
        "string" => assert!(value.is_string()),
        _ => panic!("missing field type for {value} in {schema}"),
    }
}

#[tokio::test]
async fn hosted_rate_schemas_match_reads_and_writes_via_both_routes() {
    let (app, owner) = account_app().await;
    let doc = document(&app).await;
    let modes = call(
        &app,
        &owner,
        Method::GET,
        "/system-config/media-upscale/capabilities",
        None,
    )
    .await;
    assert!(doc["paths"]["/settings/{kind}"].is_null());
    assert!(doc["paths"]["/system-config/settings/{kind}"].is_null());
    for (name, row) in cases(&modes["modes"][0]) {
        let path = format!("/settings/{name}");
        let alias = format!("/system-config{path}");
        let op = &doc["paths"][&path];
        let other = &doc["paths"][&alias];
        let request_body = &op["put"]["requestBody"];
        assert_eq!(request_body["required"], true, "{name}");
        assert_eq!(other["put"]["requestBody"], *request_body);
        let write = resolve(&doc, &request_body["content"]["application/json"]["schema"]);
        assert_eq!(write["required"], json!(["revision", "items"]));
        assert_eq!(
            write["properties"]["revision"]["maximum"],
            9_007_199_254_740_990_i64
        );
        assert_eq!(write["properties"]["items"]["maxItems"], 1000);
        let read = data_schema(&doc, &op["get"]);
        for route in [op, other] {
            for method in ["get", "put", "head"] {
                assert!(!route[method]["security"].as_array().unwrap().is_empty());
                assert!(route[method]["responses"]["403"].is_object());
            }
            assert_eq!(data_schema(&doc, &route["get"]), read);
            assert_eq!(data_schema(&doc, &route["put"]), read);
            assert!(route["put"]["responses"]["400"].is_object());
            assert!(route["put"]["responses"]["409"].is_object());
        }
        let body = json!({"revision":0,"items":[row]});
        check_fields(&doc, write, &body);
        let item = resolve(&doc, &write["properties"]["items"]["items"]);
        let invalid = request(
            &app,
            Method::PUT,
            &format!("/api{path}"),
            &owner,
            Some(json!({"items":[row]})),
        )
        .await;
        assert_eq!(invalid.0, StatusCode::BAD_REQUEST);
        for key in item["required"].as_array().unwrap() {
            let mut bad = body.clone();
            bad["items"][0]
                .as_object_mut()
                .unwrap()
                .remove(key.as_str().unwrap());
            let (status, res) =
                request(&app, Method::PUT, &format!("/api{path}"), &owner, Some(bad)).await;
            assert_eq!(
                status,
                StatusCode::BAD_REQUEST,
                "{name} missing {key} {res}"
            );
        }
        let initial = call(&app, &owner, Method::GET, &path, None).await;
        assert_eq!(initial["revision"], 0);
        check_fields(&doc, read, &initial);
        let saved = call(&app, &owner, Method::PUT, &alias, Some(body.clone())).await;
        assert_eq!(saved["revision"], 1);
        assert_eq!(saved["items"].as_array().unwrap().len(), 1);
        check_fields(&doc, read, &saved);
        assert_eq!(call(&app, &owner, Method::GET, &path, None).await, saved);
        let stale = request(
            &app,
            Method::PUT,
            &format!("/api{path}"),
            &owner,
            Some(body),
        )
        .await;
        assert_eq!(stale.0, StatusCode::CONFLICT);
        let cleared = call(
            &app,
            &owner,
            Method::PUT,
            &path,
            Some(json!({"revision":1,"items":[]})),
        )
        .await;
        assert_eq!(cleared["revision"], 2);
        assert_eq!(cleared["items"], json!([]));
        assert_eq!(call(&app, &owner, Method::GET, &alias, None).await, cleared);
    }
}

#[tokio::test]
async fn canvas_batch_delta_and_thumbnail_contracts_follow_mounted_routes() {
    let app = workspace(true).await;
    let doc = document(&app).await;
    let paths = &doc["paths"];
    let schema = |path: &str, method: &str| {
        paths[path][method]["requestBody"]["content"]["application/json"]["schema"].clone()
    };
    for path in ["/canvas-projects/{id}", "/team/canvases/{id}"] {
        let input = schema(path, "patch");
        assert_eq!(
            input["required"],
            json!(["opId", "expectedRevision", "delta"])
        );
        assert_eq!(
            input["properties"]["delta"]["properties"]["connections"]["properties"]["order"]["items"]
                ["type"],
            "string"
        );
    }
    assert_eq!(
        schema("/team/generation/batch/status", "post")["properties"]["taskIds"]["maxItems"],
        500
    );
    assert_eq!(
        schema("/task-batches/{id}", "post")["properties"]["items"]["maxItems"],
        256
    );
    assert_eq!(
        schema("/canvas-workflow-runs/{id}/retry", "post")["required"],
        json!(["expectedVersion"])
    );
    for path in [
        "/resources/{id}/thumbnail",
        "/team/resources/{id}/thumbnail",
    ] {
        assert_eq!(
            paths[path]["get"]["responses"]["200"]["content"]["image/jpeg"]["schema"]["format"],
            "binary"
        );
    }
    assert_eq!(
        paths["/team/resources/{id}/file"]["get"]["security"],
        json!([{"bearer":[]},{"mediaCookie":[]}])
    );
    assert_eq!(
        paths["/team/resources/{id}/thumbnail"]["get"]["security"],
        json!([{"bearer":[]}])
    );
}

#[tokio::test]
async fn local_workspace_lists_only_unprefixed_rates_and_accepts_documented_bodies() {
    let app = workspace(false).await;
    let doc = document(&app).await;
    let modes = call(&app, "", Method::GET, "/media-upscale/capabilities", None).await;
    for (name, row) in cases(&modes["modes"][0]) {
        let path = format!("/settings/{name}");
        assert!(doc["paths"][format!("/system-config{path}")].is_null());
        let op = &doc["paths"][&path];
        assert_eq!(op["get"]["security"], json!([]));
        assert_eq!(op["put"]["security"], json!([]));
        let saved = call(
            &app,
            "",
            Method::PUT,
            &path,
            Some(json!({"revision":0,"items":[row]})),
        )
        .await;
        assert_eq!(saved, call(&app, "", Method::GET, &path, None).await);
        check_fields(&doc, data_schema(&doc, &op["get"]), &saved);
    }
}

#[tokio::test]
async fn every_response_has_trace_headers_and_changed_endpoints_are_callable() {
    let (app, owner) = account_app().await;
    let doc = document(&app).await;
    for (path, methods) in doc["paths"].as_object().unwrap() {
        for op in methods.as_object().unwrap().values() {
            let parameters = op["parameters"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| resolve(&doc, p))
                .collect::<Vec<_>>();
            let trace = parameters
                .iter()
                .find(|p| p["name"] == "X-Canvas-Trace-ID")
                .unwrap();
            assert_eq!(trace["required"], false);
            assert_eq!(trace["schema"]["maxLength"], 96);
            assert!(parameters.iter().all(|p| p["name"] != "X-Request-ID"));
            for response in op["responses"].as_object().unwrap().values() {
                let response = resolve(&doc, response);
                for header in ["X-Canvas-Trace-ID", "X-Request-ID"] {
                    let spec = resolve(&doc, &response["headers"][header]);
                    assert_eq!(spec["schema"]["type"], "string", "{path} {header}");
                }
            }
        }
    }
    let member = create_team(&app, &owner, "工作流").await;
    for (path, token) in [
        ("/canvas-workflows", &owner),
        ("/team/canvas-workflows", &member),
    ] {
        let get = &doc["paths"][path]["get"];
        let params = get["parameters"].as_array().unwrap();
        let query = |k: &str| {
            params
                .iter()
                .find(|p| p["in"] == "query" && p["name"] == k)
                .unwrap()
        };
        assert_eq!(query("limit")["schema"]["default"], 500);
        assert_eq!(query("limit")["schema"]["maximum"], 500);
        assert_eq!(query("cursor")["schema"]["maxLength"], 2048);
        assert!(get["responses"]["400"].is_object() && get["responses"]["409"].is_object());
        let page = call(&app, token, Method::GET, &format!("{path}?limit=1"), None).await;
        check_fields(&doc, data_schema(&doc, get), &page);
        assert!(page.get("nextCursor").is_none());
        let bad = request(
            &app,
            Method::GET,
            &format!("/api{path}?limit=501"),
            token,
            None,
        )
        .await;
        assert_eq!(bad.0, StatusCode::BAD_REQUEST);
    }
    let cancel = &doc["paths"]["/resources/uploads/{id}"]["delete"];
    let param = &cancel["parameters"][0];
    assert_eq!(param["name"], "id");
    assert_eq!(param["schema"]["format"], "uuid");
    let upload = call(
        &app,
        &owner,
        Method::POST,
        "/resources/uploads",
        Some(json!({"size":24,"kind":"image","fileName":"test.png"})),
    )
    .await;
    let cancelled = call(
        &app,
        &owner,
        Method::DELETE,
        &format!(
            "/resources/uploads/{}",
            upload["uploadId"].as_str().unwrap()
        ),
        None,
    )
    .await;
    check_fields(&doc, data_schema(&doc, cancel), &cancelled);
    assert_eq!(cancelled["cancelled"], true);
}
