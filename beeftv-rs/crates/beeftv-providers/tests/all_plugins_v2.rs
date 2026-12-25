use beeftv_providers::plugin_runtime::{PluginRegistry, PluginRuntimeError, ProtocolEngine};
use beeftv_providers::plugin_v2::{
    apply_v2_auth, apply_v2_request_signing, parse_v2_manifest_providers,
};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::Path;

fn plugin_packages_dir() -> &'static Path {
    Path::new("../../../plugin-packages")
}

#[test]
fn loads_and_parses_all_real_plugin_manifests() {
    let dir = plugin_packages_dir();
    let mut manifest_files = Vec::new();
    for entry in std::fs::read_dir(dir).expect("plugin-packages dir should exist") {
        let p = entry.unwrap().path();
        if p.is_dir() && p.join("manifest.json").is_file() {
            manifest_files.push(p.join("manifest.json"));
        }
    }
    manifest_files.sort();
    assert!(
        manifest_files.len() >= 65,
        "expected >= 65 manifests, got {}",
        manifest_files.len()
    );

    let mut expected_providers = 0usize;
    for path in &manifest_files {
        let raw = std::fs::read_to_string(path).unwrap();
        let parsed = parse_v2_manifest_providers(&raw)
            .unwrap_or_else(|e| panic!("failed to parse {}: {e}", path.display()));
        assert!(
            !parsed.is_empty(),
            "manifest has no providers: {}",
            path.display()
        );
        expected_providers += parsed.len();
    }

    let registry = PluginRegistry::with_builtins();
    let loaded = registry.load_from_dir(dir);
    assert_eq!(
        loaded, expected_providers,
        "all providers from all manifests must load cleanly"
    );

    // Every DeclarativeV2 plugin must build a valid submit request for minimal context
    let mut v2_count = 0usize;
    for manifest in registry.list_manifests() {
        let plugin = registry.get(&manifest.id).unwrap();
        if !matches!(plugin.engine, ProtocolEngine::DeclarativeV2(_)) {
            continue;
        }
        v2_count += 1;
        let ctx = json!({
            "kind": manifest.kind,
            "model": "test-model",
            "prompt": "A quiet street in rain",
            "messages": [{ "role": "user", "content": "hello" }],
            "instructions": "Be concise",
            "duration": 5,
            "aspectRatio": "16:9",
            "input": {
                "model": "test-model",
                "prompt": "A quiet street in rain",
                "messages": [{ "role": "user", "content": "hello" }],
                "instructions": "Be concise",
                "duration": 5,
                "aspectRatio": "16:9"
            }
        });
        match plugin.build_submit_request(&ctx) {
            Ok(req) => {
                assert!(
                    !req.method.trim().is_empty(),
                    "empty method for {}",
                    manifest.id
                );
                assert!(
                    !req.path.trim().is_empty(),
                    "empty path for {}",
                    manifest.id
                );
            }
            Err(PluginRuntimeError::Validation(msg)) => {
                // Valid declarative validation rule executed cleanly against minimal fixture
                assert!(
                    !msg.trim().is_empty(),
                    "empty validation error for {}",
                    manifest.id
                );
            }
            Err(err) => {
                panic!("build_submit_request failed for {}: {err}", manifest.id);
            }
        }
    }
    assert!(v2_count >= 65);
}

#[test]
fn verifies_auth_drivers_validations_multipart_and_binary_payload() {
    let registry = PluginRegistry::with_builtins();
    let loaded = registry.load_from_dir(plugin_packages_dir());
    assert!(loaded >= 65);

    // 1. anthropic auth -> x-api-key + anthropic-version
    let claude = registry.get("claude-api").expect("claude-api plugin");
    let mut headers = BTreeMap::new();
    let mut query = Vec::new();
    assert!(matches!(
        apply_v2_auth(claude.auth_spec(), "", "", &mut headers, &mut query),
        Err(PluginRuntimeError::Auth(_))
    ));
    apply_v2_auth(claude.auth_spec(), "sk-ant-test", "", &mut headers, &mut query).unwrap();
    assert_eq!(headers.get("x-api-key").map(String::as_str), Some("sk-ant-test"));
    assert_eq!(
        headers.get("anthropic-version").map(String::as_str),
        Some("2023-06-01")
    );

    // 2. google-api-key auth -> x-goog-api-key
    for id in ["gemini-image", "gemini-veo"] {
        let plugin = registry.get(id).unwrap_or_else(|| panic!("{id} missing"));
        let mut h = BTreeMap::new();
        let mut q = Vec::new();
        assert!(matches!(
            apply_v2_auth(plugin.auth_spec(), "", "", &mut h, &mut q),
            Err(PluginRuntimeError::Auth(_))
        ));
        apply_v2_auth(plugin.auth_spec(), "AIza-test", "", &mut h, &mut q).unwrap();
        assert_eq!(h.get("x-goog-api-key").map(String::as_str), Some("AIza-test"));
    }

    // 3. cloud signature auth validates missing secretKey and signs realistic endpoints
    for (id, endpoint, expected_prefix) in [
        (
            "aws-bedrock-converse",
            "https://bedrock-runtime.us-east-1.amazonaws.com/model/test/converse",
            "AWS4-HMAC-SHA256 ",
        ),
        (
            "tencent-hunyuan-image",
            "https://hunyuan.tencentcloudapi.com/",
            "TC3-HMAC-SHA256 ",
        ),
        (
            "volcengine-jimeng-image",
            "https://visual.volcengineapi.com/?Action=CVProcess&Version=2022-08-31",
            "HMAC-SHA256 ",
        ),
    ] {
        let plugin = registry.get(id).unwrap_or_else(|| panic!("{id} missing"));
        let mut h = BTreeMap::new();
        let mut q = Vec::new();
        assert!(matches!(
            apply_v2_auth(plugin.auth_spec(), "ak", "", &mut h, &mut q),
            Err(PluginRuntimeError::Auth(_))
        ));
        apply_v2_auth(plugin.auth_spec(), "ak", "sk", &mut h, &mut q).unwrap();
        let mut req_headers = reqwest::header::HeaderMap::new();
        apply_v2_request_signing(
            plugin.auth_spec(),
            "ak",
            "sk",
            "POST",
            endpoint,
            &mut req_headers,
            br#"{"prompt":"hi"}"#,
        )
        .unwrap_or_else(|e| panic!("{id} signing failed: {e}"));
        let auth_hdr = req_headers
            .get(reqwest::header::AUTHORIZATION)
            .unwrap()
            .to_str()
            .unwrap();
        assert!(
            auth_hdr.starts_with(expected_prefix),
            "{id} unexpected Authorization: {auth_hdr}"
        );
    }

    // 4. validations on newapi-video-references
    let newapi = registry
        .get("newapi-video-references")
        .expect("newapi-video-references plugin");
    let err_video = newapi
        .build_submit_request(&json!({
            "model": "seedance",
            "prompt": "test",
            "videos": [{ "value": "https://cdn.invalid/ref.mp4" }]
        }))
        .unwrap_err();
    match err_video {
        PluginRuntimeError::Validation(msg) => {
            assert!(msg.contains("参考视频"), "unexpected message: {msg}");
        }
        other => panic!("expected Validation error, got {other}"),
    }
    let err_frame = newapi
        .build_submit_request(&json!({
            "model": "seedance",
            "prompt": "test",
            "images": [{ "role": "first_frame", "value": "https://cdn.invalid/f.png" }]
        }))
        .unwrap_err();
    match err_frame {
        PluginRuntimeError::Validation(msg) => {
            assert!(msg.contains("关键帧"), "unexpected message: {msg}");
        }
        other => panic!("expected Validation error, got {other}"),
    }

    // 5. multipart files for ideogram-image, stability-image, openai-image
    for id in ["ideogram-image", "stability-image", "openai-image"] {
        let plugin = registry.get(id).unwrap_or_else(|| panic!("{id} missing"));
        let req = plugin
            .build_submit_request(&json!({
                "model": "img-model",
                "prompt": "restyle",
                "images": [
                    { "role": "edit_source", "value": "data:image/png;base64,AA==", "order": 0 },
                    { "role": "mask", "value": "data:image/png;base64,AQ==", "order": 1 }
                ]
            }))
            .unwrap_or_else(|e| panic!("{id} multipart submit failed: {e}"));
        assert!(req.multipart, "{id} should emit multipart=true");
        assert!(!req.files.is_empty(), "{id} should include file parts");
    }

    // openai-image switches back to application/json when no images are attached
    let openai_img = registry.get("openai-image").unwrap();
    let json_req = openai_img
        .build_submit_request(&json!({
            "model": "gpt-image-1",
            "prompt": "plain text to image"
        }))
        .unwrap();
    assert!(!json_req.multipart);
    assert!(json_req.files.is_empty());

    // 6. binaryPayload on openai-audio + variable evaluation
    let openai_audio = registry.get("openai-audio").expect("openai-audio plugin");
    assert!(openai_audio.expects_binary_payload());
    let audio_req = openai_audio
        .build_submit_request(&json!({
            "model": "minimax-music-01",
            "prompt": "calm piano"
        }))
        .unwrap();
    assert_eq!(audio_req.path, "/v1/audio/speech");
    let body = audio_req.body.unwrap();
    assert_eq!(body["response_format"], "mp3");
    assert_eq!(body["metadata"]["audio_setting"]["sample_rate"], 44100);
}
