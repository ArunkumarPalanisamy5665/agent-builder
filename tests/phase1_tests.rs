use serde_json::json;
use std::fs;
use tempfile::tempdir;

use master_agent::config::{AppConfig, PricingVerificationConfig, ProviderConfig, VerificationMode};
use master_agent::providers::discovery::{evaluate_model_free_status, verify_api_pricing};
use master_agent::providers::types::FreeStatus;
use master_agent::security::policy::{
    evaluate_file_edit, evaluate_shell_command, resolve_confined_path, DangerCategory, Decision,
};
use master_agent::security::AgentMode;
use master_agent::storage::snapshots::SnapshotStore;
use master_agent::tools;

#[test]
fn strict_price_verifier_blocks_unknown_and_paid() {
    assert_eq!(verify_api_pricing(None).0, FreeStatus::UnknownPrice);
    assert_eq!(verify_api_pricing(Some(&json!({}))).0, FreeStatus::UnknownPrice);
    assert_eq!(
        verify_api_pricing(Some(&json!({ "prompt": "0", "completion": "0.0001" }))).0,
        FreeStatus::Paid
    );
    assert_eq!(
        verify_api_pricing(Some(&json!({ "prompt": "0", "completion": "0", "request": "0.01" }))).0,
        FreeStatus::Paid
    );
    assert_eq!(
        verify_api_pricing(Some(&json!({ "prompt": "0", "completion": "0" }))).0,
        FreeStatus::VerifiedApiZeroPrice
    );
}

#[test]
fn allowlist_provider_blocks_unverified_models() {
    let prov = ProviderConfig {
        id: "google".into(),
        name: "Google".into(),
        enabled: true,
        optional: false,
        base_url: "https://example.com".into(),
        models_url: "https://example.com/models".into(),
        api_key_env: "GEMINI_API_KEY".into(),
        keychain_service: "test".into(),
        pricing_verification: PricingVerificationConfig {
            mode: VerificationMode::VerifiedAllowlist,
            verified_free_models: vec!["gemini-2.5-flash".into()],
            notes: String::new(),
        },
        default_headers: Default::default(),
        preferred_families: vec![],
        blocked_model_patterns: vec![],
    };

    assert_eq!(
        evaluate_model_free_status(&prov, "gemini-2.5-pro", None).0,
        FreeStatus::UnknownPrice
    );
    assert_eq!(
        evaluate_model_free_status(&prov, "gemini-2.5-flash", None).0,
        FreeStatus::VerifiedAllowlist
    );
}

#[test]
fn ollama_is_disabled_by_default() {
    let cfg = AppConfig::load(Some(std::path::Path::new("config/providers.json"))).unwrap();
    let ollama = cfg.provider("ollama").expect("ollama entry should exist");
    assert!(!ollama.enabled);
    assert!(ollama.optional);
}

#[test]
fn auto_mode_still_asks_for_dangerous_commands() {
    let dir = tempdir().unwrap();
    let root = dir.path();

    for (cmd, expected) in [
        ("rm -rf build", DangerCategory::Delete),
        ("git clean -fd", DangerCategory::Delete),
        ("git push origin main", DangerCategory::GitPush),
        ("npm install lodash", DangerCategory::Install),
        ("cargo add serde", DangerCategory::Install),
        ("flutter pub add http", DangerCategory::Install),
        ("curl https://example.com", DangerCategory::Network),
        ("git clone https://example.com/repo.git", DangerCategory::Network),
        ("cat /etc/passwd", DangerCategory::OutsideProjectRoot),
        ("ls ../secret", DangerCategory::OutsideProjectRoot),
    ] {
        match evaluate_shell_command(AgentMode::Auto, cmd, root, root) {
            Decision::Ask { category, .. } => assert_eq!(category, expected, "cmd: {}", cmd),
            other => panic!("Expected Ask for `{}`, got {:?}", cmd, other),
        }
    }

    assert_eq!(
        evaluate_shell_command(AgentMode::Auto, "cargo test", root, root),
        Decision::Allow
    );
}

#[test]
fn path_confinement_blocks_traversal_and_plan_mode_blocks_edits() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    assert!(resolve_confined_path(root, "../outside.txt").is_err());
    assert!(resolve_confined_path(root, "nested/ok.txt").is_ok());

    match evaluate_file_edit(AgentMode::Plan, root, "nested/ok.txt") {
        Decision::Deny { .. } => {}
        other => panic!("Expected Deny in Plan mode, got {:?}", other),
    }
}

#[test]
fn edit_and_snapshot_rollback_roundtrip() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let file_path = root.join("hello.txt");
    fs::write(&file_path, "line one\nline two\n").unwrap();

    let (snap_id, diff) = tools::fs::edit_file(root, "hello.txt", "line two", "line TWO").unwrap();
    assert!(diff.contains("-line two"));
    assert!(diff.contains("+line TWO"));
    assert_eq!(fs::read_to_string(&file_path).unwrap(), "line one\nline TWO\n");

    let store = SnapshotStore::new(root);
    store.rollback(Some(&snap_id)).unwrap();
    assert_eq!(fs::read_to_string(&file_path).unwrap(), "line one\nline two\n");
}
