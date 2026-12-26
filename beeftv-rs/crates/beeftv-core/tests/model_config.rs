use beeftv_core::{crypto, model_config};
use serde_json::{Value, json};
use std::fs;
use uuid::Uuid;

#[test]
fn plaintext_upgrade_preserves_hidden_values_and_never_overwrites_unreadable_data() {
    let dir = std::env::temp_dir().join(format!("beeftv-model-config-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("model-config.json");
    let config = json!({
        "channels": [{
            "id":"studio", "baseUrl":"https://models.invalid", "apiFormat":"openai",
            "apiKey":"fixture-primary", "secretKey":"fixture-secondary",
            "headers":[{"name":"x-studio","value":"fixture-custom"}],
            "extra":{"Authorization":"fixture-extra"}
        }],
        "apiKey":"fixture-legacy", "textModel":"studio::demo"
    });
    fs::write(&path, json!({"revision":5, "config": config}).to_string()).unwrap();
    let loaded = model_config::load(&dir).unwrap();
    assert_eq!(loaded.revision, 5);
    assert_eq!(loaded.config, config);
    let disk = fs::read_to_string(&path).unwrap();
    assert!(disk.starts_with(crypto::PREFIX));
    assert!(!disk.contains("fixture-"));
    let mut view = model_config::public_config(loaded.config);
    assert!(!view.to_string().contains("fixture-"));
    for field in ["hasApiKey", "hasSecretKey", "hasHeaders"] {
        assert_eq!(view["channels"][0][field], true);
    }
    view["channels"][0]["name"] = json!("新名字");
    assert_eq!(model_config::save(&dir, view.clone(), 5).unwrap(), 6);
    assert!(model_config::save(&dir, view.clone(), 5).is_err());
    let saved = model_config::load(&dir).unwrap().config;
    for field in ["apiKey", "secretKey", "headers"] {
        assert_eq!(saved["channels"][0][field], config["channels"][0][field]);
    }
    assert_eq!(saved["apiKey"], config["apiKey"]);
    view["channels"][0]["baseUrl"] = json!("https://other.invalid");
    assert!(model_config::save(&dir, view, 6).is_err());
    let protected = fs::read(&path).unwrap();
    fs::remove_file(dir.join(".settings-key")).unwrap();
    assert!(model_config::load(&dir).is_err());
    assert!(model_config::save(&dir, json!({"channels":[]}), 6).is_err());
    assert_eq!(fs::read(&path).unwrap(), protected);
    assert!(!dir.join(".settings-key").exists());
    fs::write(&path, b"{corrupt").unwrap();
    assert!(model_config::save(&dir, Value::Object(Default::default()), 1).is_err());
    assert_eq!(fs::read(&path).unwrap(), b"{corrupt");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn imported_go_envelope_keeps_revision_source_and_redacts_secrets() {
    let dir = std::env::temp_dir().join(format!("beeftv-go-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("local-model-config.json");
    let dst = dir.join("model-config.json");
    let document = json!({"schemaVersion":1,"revision":17,"presetVersions":{"demo":2},
        "assistantDefaultAuthorization":"old-agent","config":{"channels":[{"id":"kept","apiKey":"fixture-key",
        "baseUrl":"https://example.invalid","headers":[{"name":"X-Test","value":"fixture-head"}]}]}});
    let old=json!({"schemaVersion":2,"encryptedConfig":crypto::encrypt(&dir,&document.to_string()).unwrap()}).to_string();
    fs::write(&path, &old).unwrap();
    let imported = model_config::load(&dir).unwrap();
    assert_eq!(imported.revision, 17);
    assert_eq!(imported.health, "migrated");
    assert_eq!(imported.config, document["config"]);
    let mut view = model_config::public_config(imported.config);
    assert!(!view.to_string().contains("fixture-"));
    view["channels"][0]["name"] = json!("after");
    assert_eq!(model_config::save(&dir, view, 17).unwrap(), 18);
    assert_eq!(fs::read_to_string(&path).unwrap(), old);
    let native = fs::read_to_string(&dst).unwrap();
    assert!(native.starts_with(crypto::PREFIX) && !native.contains("fixture-"));
    let reopened = model_config::load(&dir).unwrap();
    assert_eq!(reopened.revision, 18);
    assert_eq!(reopened.config["channels"][0]["apiKey"], "fixture-key");
    assert_eq!(reopened.config["channels"][0]["name"], "after");
    fs::write(
        &path,
        json!({"schemaVersion":1,"revision":18,"config":{}}).to_string(),
    )
    .unwrap();
    assert!(model_config::load(&dir).is_err());
    assert!(model_config::save(&dir, json!({}), 18).is_err());
    assert_eq!(fs::read_to_string(&dst).unwrap(), native);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn missing_go_key_or_primary_invalid_documents_and_colliding_sources_fail_closed() {
    let dir = std::env::temp_dir().join(format!("beeftv-old-config-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("local-model-config.json");
    let dst = dir.join("model-config.json");
    let backup = dir.join("local-model-config.json.bak");
    fs::write(&backup, "{}").unwrap();
    assert!(model_config::load(&dir).is_err());
    for bad in [
        json!({"schemaVersion":2,"encryptedConfig":"enc:v1:malformed"}),
        json!({"schemaVersion":2,"config":{}}),
        json!({"schemaVersion":1,"revision":-1,"config":{}}),
        json!({"schemaVersion":1,"revision":1,"config":{"channels":23}}),
        json!({"revision":1,"config":{}}),
        json!({"schemaVersion":99,"revision":4,"config":{}}),
    ] {
        fs::write(&path, bad.to_string()).unwrap();
        assert!(model_config::load(&dir).is_err());
        assert!(!dst.exists());
        assert!(!dir.join(".settings-key").exists());
    }
    fs::write(
        &path,
        json!({"schemaVersion":1,"revision":0,"config":{"channels":[]}}).to_string(),
    )
    .unwrap();
    fs::write(
        &dst,
        json!({"revision":2,"config":{"channels":[]}}).to_string(),
    )
    .unwrap();
    assert!(model_config::load(&dir).is_err());
    fs::remove_file(&dst).unwrap();
    assert_eq!(model_config::load(&dir).unwrap().revision, 1);
    assert_eq!(fs::read_to_string(&backup).unwrap(), "{}");
    fs::remove_dir_all(&dir).unwrap();
}
