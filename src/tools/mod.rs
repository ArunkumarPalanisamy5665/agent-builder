pub mod fs;
pub mod search;
pub mod shell;

use serde_json::json;
use crate::providers::types::{ToolDefinition, ToolDefinitionFunction};

pub fn tool_definitions() -> Vec<ToolDefinition> {
    vec![
        ToolDefinition {
            kind: "function".into(),
            function: ToolDefinitionFunction {
                name: "find_symbols".into(),
                description: "Search the persistent tree-sitter + SQLite symbol index (Dart, Kotlin, Rust, TypeScript, JavaScript, Python) for classes, structs, enums, interfaces, functions, and methods. Always prefer this first to locate definitions with minimal tokens.".into(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "query": { "type": "string", "description": "Symbol name or substring" },
                        "kind": { "type": "string", "description": "Optional filter: class, struct, enum, interface, trait, mixin, extension, object, function, method" },
                        "language": { "type": "string", "description": "Optional filter: dart, kotlin, rust, typescript, tsx, javascript, python" },
                        "max_results": { "type": "integer", "default": 25 }
                    },
                    "required": ["query"]
                }),
            },
        },
        ToolDefinition {
            kind: "function".into(),
            function: ToolDefinitionFunction {
                name: "read_file".into(),
                description: "Read a text file inside the project root with optional line range.".into(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "start_line": { "type": "integer" },
                        "end_line": { "type": "integer" }
                    },
                    "required": ["path"]
                }),
            },
        },
        ToolDefinition {
            kind: "function".into(),
            function: ToolDefinitionFunction {
                name: "list_dir".into(),
                description: "List files and directories inside a project directory.".into(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "default": "." }
                    }
                }),
            },
        },
        ToolDefinition {
            kind: "function".into(),
            function: ToolDefinitionFunction {
                name: "search_text".into(),
                description: "Fast regex text search across files inside the project root.".into(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "query": { "type": "string" },
                        "path": { "type": "string", "default": "." },
                        "max_results": { "type": "integer", "default": 40 }
                    },
                    "required": ["query"]
                }),
            },
        },
        ToolDefinition {
            kind: "function".into(),
            function: ToolDefinitionFunction {
                name: "edit_file".into(),
                description: "Replace an exact unique string in an existing file. Creates a pre-edit snapshot and shows a unified diff.".into(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "target": { "type": "string" },
                        "replacement": { "type": "string" }
                    },
                    "required": ["path", "target", "replacement"]
                }),
            },
        },
        ToolDefinition {
            kind: "function".into(),
            function: ToolDefinitionFunction {
                name: "write_file".into(),
                description: "Create or overwrite a file inside the project root. Creates a pre-edit snapshot first.".into(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "content": { "type": "string" }
                    },
                    "required": ["path", "content"]
                }),
            },
        },
        ToolDefinition {
            kind: "function".into(),
            function: ToolDefinitionFunction {
                name: "run_command".into(),
                description: "Run a shell command inside the project root. Subject to Plan/Ask/Auto safety rules; deletes, git push, installs, network commands, and outside-root access always ask the user.".into(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "command": { "type": "string" },
                        "timeout_seconds": { "type": "integer", "default": 60 }
                    },
                    "required": ["command"]
                }),
            },
        },
    ]
}
