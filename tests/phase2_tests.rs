use std::fs;
use std::path::Path;
use tempfile::tempdir;

use master_agent::agent::context::{compact_history, trim_tool_output};
use master_agent::index::parser::extract_symbols;
use master_agent::index::SymbolIndex;
use master_agent::providers::types::{ChatMessage, TokenUsage};

#[test]
fn parses_dart_symbols() {
    let src = r#"
class UserService {
  String formatName(String name) {
    final trimmed = name.trim();
    return trimmed;
  }
}

bool isValidEmail(String email) {
  return email.contains('@');
}
"#;
    let syms = extract_symbols(Path::new("lib/user_service.dart"), src);
    let names: Vec<&str> = syms.iter().map(|s| s.name.as_str()).collect();
    assert!(names.contains(&"UserService"), "got {:?}", syms);
    assert!(names.contains(&"formatName"), "got {:?}", syms);
    assert!(names.contains(&"isValidEmail"), "got {:?}", syms);
    assert!(syms.iter().all(|s| s.language == "dart"));

    // Verify no duplicate entries for Dart methods and full body end_line.
    let format_hits: Vec<_> = syms.iter().filter(|s| s.name == "formatName").collect();
    assert_eq!(format_hits.len(), 1, "expected 1 deduped formatName, got {:?}", format_hits);
    assert_eq!(format_hits[0].kind, "method");
    assert!(
        format_hits[0].end_line > format_hits[0].start_line,
        "expected full body line range, got {:?}",
        format_hits[0]
    );
}

#[test]
fn parses_kotlin_symbols() {
    let src = r#"
package com.example.demo

interface Greeter {
    fun greet(name: String): String
}

class MainActivity : Greeter {
    override fun greet(name: String): String = "Hi $name"

    fun calculateDiscount(price: Int, percent: Int): Int {
        return price - (price * percent / 100)
    }
}
"#;
    let syms = extract_symbols(Path::new("android/MainActivity.kt"), src);
    let names: Vec<&str> = syms.iter().map(|s| s.name.as_str()).collect();
    assert!(names.contains(&"MainActivity"), "got {:?}", syms);
    assert!(names.contains(&"calculateDiscount"), "got {:?}", syms);
    assert!(names.contains(&"greet"), "got {:?}", syms);
    assert!(syms.iter().all(|s| s.language == "kotlin"));
}

#[test]
fn parses_rust_ts_python_symbols() {
    let rs = "pub struct Invoice { pub total: i64 }\npub fn apply_tax(a: i64) -> i64 { a }\n";
    let rs_syms = extract_symbols(Path::new("src/billing.rs"), rs);
    assert!(rs_syms.iter().any(|s| s.name == "Invoice" && s.kind == "struct"));
    assert!(rs_syms.iter().any(|s| s.name == "apply_tax" && s.kind == "function"));

    let ts = "export interface User { id: string }\nexport function loadUser(id: string) { return id; }\n";
    let ts_syms = extract_symbols(Path::new("src/user.ts"), ts);
    assert!(ts_syms.iter().any(|s| s.name == "User"));
    assert!(ts_syms.iter().any(|s| s.name == "loadUser"));

    let py = "class Worker:\n    pass\n\ndef run_job():\n    return True\n";
    let py_syms = extract_symbols(Path::new("worker.py"), py);
    assert!(py_syms.iter().any(|s| s.name == "Worker"));
    assert!(py_syms.iter().any(|s| s.name == "run_job"));
}

#[test]
fn sqlite_index_persists_syncs_incrementally_and_removes_deleted() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("lib")).unwrap();
    fs::create_dir_all(root.join("android")).unwrap();

    fs::write(
        root.join("lib/auth.dart"),
        "class AuthService { void login() {} }\n",
    )
    .unwrap();
    fs::write(
        root.join("android/Helper.kt"),
        "class Helper { fun compute(): Int = 42 }\n",
    )
    .unwrap();

    let mut idx = SymbolIndex::open(root).unwrap();
    let first = idx.sync().unwrap();
    assert_eq!(first.indexed_files, 2);
    assert_eq!(first.removed_files, 0);

    let hits = idx.search("compute", None, Some("kotlin"), 10).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].file_path, "android/Helper.kt");

    let dart_hits = idx.search("AuthService", Some("class"), Some("dart"), 10).unwrap();
    assert_eq!(dart_hits.len(), 1);

    // Second sync skips unchanged files.
    let second = idx.sync().unwrap();
    assert_eq!(second.indexed_files, 0);
    assert_eq!(second.skipped_unchanged, 2);

    // Remove a file and verify cleanup.
    fs::remove_file(root.join("android/Helper.kt")).unwrap();
    let third = idx.sync().unwrap();
    assert_eq!(third.removed_files, 1);
    assert!(idx.search("compute", None, None, 10).unwrap().is_empty());
}

#[test]
fn tool_output_trimming_preserves_head_and_tail() {
    let big = format!("START_MARKER\n{}\nEND_MARKER", "x".repeat(10_000));
    let trimmed = trim_tool_output(&big, 1_000);
    assert!(trimmed.contains("START_MARKER"));
    assert!(trimmed.contains("END_MARKER"));
    assert!(trimmed.contains("output trimmed"));
    assert!(trimmed.len() < 1_500);
}

#[test]
fn history_compaction_shrinks_old_tool_outputs_only() {
    let big = "line one\n".to_string() + &"a".repeat(4_000);
    let mut messages = vec![
        ChatMessage::system("sys prompt"),
        ChatMessage::user("first question"),
        ChatMessage::tool_result("c1", "read_file", big.clone()),
        ChatMessage::tool_result("c2", "search_text", big.clone()),
        ChatMessage::user("recent question"),
        ChatMessage::tool_result("c3", "read_file", "recent small output"),
    ];

    let compacted = compact_history(&mut messages, 500, 0.5, 2);
    assert!(compacted >= 1);
    assert_eq!(messages[0].content.as_deref(), Some("sys prompt"));
    assert_eq!(messages[1].content.as_deref(), Some("first question"));
    assert!(messages[2].content.as_deref().unwrap().starts_with("[compacted tool output"));
    assert_eq!(messages[4].content.as_deref(), Some("recent question"));
    assert_eq!(messages[5].content.as_deref(), Some("recent small output"));
}

#[test]
fn token_usage_accumulates_and_tracks_estimated_flag() {
    let mut total = TokenUsage::default();
    total.add(&TokenUsage {
        prompt_tokens: 100,
        completion_tokens: 20,
        total_tokens: 120,
        estimated: false,
    });
    assert!(!total.estimated);
    total.add(&TokenUsage {
        prompt_tokens: 50,
        completion_tokens: 10,
        total_tokens: 60,
        estimated: true,
    });
    assert_eq!(total.total_tokens, 180);
    assert!(total.estimated);
}

#[test]
fn separate_compaction_threshold_triggers_independently_of_max_tokens() {
    use master_agent::agent::context::compact_history_at_threshold;
    let big = "line one\n".to_string() + &"b".repeat(4_000);
    let mut messages = vec![
        ChatMessage::system("sys"),
        ChatMessage::user("audit files"),
        ChatMessage::tool_result("c1", "read_file", big.clone()),
        ChatMessage::tool_result("c2", "read_file", big.clone()),
        ChatMessage::tool_result("c3", "read_file", "recent small"),
    ];
    let compacted = compact_history_at_threshold(&mut messages, 400, 1);
    assert!(compacted >= 1);
    assert!(messages[2].content.as_deref().unwrap().starts_with("[compacted tool output"));
    assert_eq!(messages[4].content.as_deref(), Some("recent small"));
}

#[test]
fn detects_daily_quota_429_errors() {
    use master_agent::providers::router::is_daily_quota_error;
    assert!(is_daily_quota_error(
        r#"HTTP 429: {"error":{"message":"Rate limit exceeded: free-models-per-day."}}"#
    ));
    assert!(is_daily_quota_error("free_daily_limit reached"));
    assert!(!is_daily_quota_error("HTTP 429: Rate limit exceeded: requests per minute"));
}

#[test]
fn config_blocks_scaledown_toolcall_model() {
    use master_agent::config::AppConfig;
    let cfg = AppConfig::load(Some(Path::new("config/providers.json"))).unwrap();
    let openrouter = cfg.provider("openrouter").unwrap();
    assert!(openrouter
        .blocked_model_patterns
        .iter()
        .any(|p| p == "scaledown/toolcall"));
}
