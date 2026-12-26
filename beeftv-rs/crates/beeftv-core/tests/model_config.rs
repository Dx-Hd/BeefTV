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
