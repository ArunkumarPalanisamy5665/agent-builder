use std::path::Path;
use tree_sitter::{Language, Node, Parser};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedSymbol {
    pub name: String,
    pub kind: String,
    pub language: String,
    pub start_line: usize,
    pub end_line: usize,
    pub signature: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SupportedLang {
    Rust,
    Dart,
    Kotlin,
    JavaScript,
    TypeScript,
    Tsx,
    Python,
}

impl SupportedLang {
    pub fn from_path(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?.to_lowercase();
        match ext.as_str() {
            "rs" => Some(Self::Rust),
            "dart" => Some(Self::Dart),
            "kt" | "kts" => Some(Self::Kotlin),
            "js" | "mjs" | "cjs" | "jsx" => Some(Self::JavaScript),
            "ts" | "mts" | "cts" => Some(Self::TypeScript),
            "tsx" => Some(Self::Tsx),
            "py" => Some(Self::Python),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::Dart => "dart",
            Self::Kotlin => "kotlin",
            Self::JavaScript => "javascript",
            Self::TypeScript => "typescript",
            Self::Tsx => "tsx",
            Self::Python => "python",
        }
    }

    fn ts_language(&self) -> Language {
        match self {
            Self::Rust => tree_sitter_rust::LANGUAGE.into(),
            Self::Dart => tree_sitter_dart::LANGUAGE.into(),
            Self::Kotlin => tree_sitter_kotlin_ng::LANGUAGE.into(),
            Self::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
            Self::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            Self::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
            Self::Python => tree_sitter_python::LANGUAGE.into(),
        }
    }
}

pub fn extract_symbols(path: &Path, source: &str) -> Vec<ExtractedSymbol> {
    let Some(lang) = SupportedLang::from_path(path) else {
        return Vec::new();
    };
    let mut parser = Parser::new();
    if parser.set_language(&lang.ts_language()).is_err() {
        return Vec::new();
    }
    let Some(tree) = parser.parse(source, None) else {
        return Vec::new();
    };

    let bytes = source.as_bytes();
    let mut out = Vec::new();
    walk_node(tree.root_node(), bytes, lang, &mut out);
    out
}

fn node_text<'a>(node: Node<'a>, src: &'a [u8]) -> &'a str {
    node.utf8_text(src).unwrap_or("").trim()
}

fn first_line_signature(node: Node<'_>, src: &[u8]) -> String {
    let text = node_text(node, src);
    let first = text.lines().next().unwrap_or("").trim();
    if first.chars().count() > 140 {
        let head: String = first.chars().take(137).collect();
        format!("{}...", head)
    } else {
        first.to_string()
    }
}

fn find_identifier(node: Node<'_>, src: &[u8], kinds: &[&str]) -> Option<String> {
    if let Some(name_node) = node.child_by_field_name("name") {
        let t = node_text(name_node, src);
        if !t.is_empty() {
            return Some(t.to_string());
        }
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if kinds.contains(&child.kind()) {
            let t = node_text(child, src);
            if !t.is_empty() {
                return Some(t.to_string());
            }
        }
    }
    None
}

fn push_sym(out: &mut Vec<ExtractedSymbol>, node: Node<'_>, src: &[u8], lang: SupportedLang, kind: &str, name: String) {
    if name.is_empty() {
        return;
    }
    out.push(ExtractedSymbol {
        name,
        kind: kind.to_string(),
        language: lang.as_str().to_string(),
        start_line: node.start_position().row + 1,
        end_line: node.end_position().row + 1,
        signature: first_line_signature(node, src),
    });
}

fn walk_node(node: Node<'_>, src: &[u8], lang: SupportedLang, out: &mut Vec<ExtractedSymbol>) {
    let k = node.kind();

    match lang {
        SupportedLang::Rust => match k {
            "function_item" => {
                if let Some(name) = find_identifier(node, src, &["identifier"]) {
                    push_sym(out, node, src, lang, "function", name);
                }
            }
            "struct_item" => {
                if let Some(name) = find_identifier(node, src, &["type_identifier"]) {
                    push_sym(out, node, src, lang, "struct", name);
                }
            }
            "enum_item" => {
                if let Some(name) = find_identifier(node, src, &["type_identifier"]) {
                    push_sym(out, node, src, lang, "enum", name);
                }
            }
            "trait_item" => {
                if let Some(name) = find_identifier(node, src, &["type_identifier"]) {
                    push_sym(out, node, src, lang, "trait", name);
                }
            }
            "impl_item" => {
                if let Some(ty) = node.child_by_field_name("type") {
                    push_sym(out, node, src, lang, "impl", node_text(ty, src).to_string());
                }
            }
            "mod_item" => {
                if let Some(name) = find_identifier(node, src, &["identifier"]) {
                    push_sym(out, node, src, lang, "module", name);
                }
            }
            _ => {}
        },
        SupportedLang::Dart => match k {
            "class_definition" | "class_declaration" => {
                if let Some(name) = find_identifier(node, src, &["identifier", "type_identifier"]) {
                    push_sym(out, node, src, lang, "class", name);
                }
            }
            "enum_declaration" => {
                if let Some(name) = find_identifier(node, src, &["identifier", "type_identifier"]) {
                    push_sym(out, node, src, lang, "enum", name);
                }
            }
            "mixin_declaration" => {
                if let Some(name) = find_identifier(node, src, &["identifier", "type_identifier"]) {
                    push_sym(out, node, src, lang, "mixin", name);
                }
            }
            "extension_declaration" => {
                if let Some(name) = find_identifier(node, src, &["identifier", "type_identifier"]) {
                    push_sym(out, node, src, lang, "extension", name);
                }
            }
            "function_signature" | "function_declaration" => {
                // Skip nested signatures inside method_signature / method_declaration to prevent duplicates.
                let inside_method = node
                    .parent()
                    .map(|p| matches!(p.kind(), "method_signature" | "method_declaration"))
                    .unwrap_or(false);
                if !inside_method {
                    if let Some(name) = find_identifier(node, src, &["identifier"]) {
                        let end_line = dart_body_end_line(node);
                        out.push(ExtractedSymbol {
                            name,
                            kind: "function".to_string(),
                            language: lang.as_str().to_string(),
                            start_line: node.start_position().row + 1,
                            end_line,
                            signature: first_line_signature(node, src),
                        });
                    }
                }
            }
            "method_signature" | "method_declaration" => {
                if let Some(name) = find_method_name_dart(node, src) {
                    let end_line = dart_body_end_line(node);
                    out.push(ExtractedSymbol {
                        name,
                        kind: "method".to_string(),
                        language: lang.as_str().to_string(),
                        start_line: node.start_position().row + 1,
                        end_line,
                        signature: first_line_signature(node, src),
                    });
                }
            }
            "getter_signature" | "setter_signature" => {
                let inside_method = node
                    .parent()
                    .map(|p| matches!(p.kind(), "method_signature" | "method_declaration"))
                    .unwrap_or(false);
                if !inside_method {
                    if let Some(name) = find_identifier(node, src, &["identifier"]) {
                        let end_line = dart_body_end_line(node);
                        out.push(ExtractedSymbol {
                            name,
                            kind: "method".to_string(),
                            language: lang.as_str().to_string(),
                            start_line: node.start_position().row + 1,
                            end_line,
                            signature: first_line_signature(node, src),
                        });
                    }
                }
            }
            _ => {}
        },
        SupportedLang::Kotlin => match k {
            "class_declaration" => {
                if let Some(name) = find_identifier(node, src, &["simple_identifier", "type_identifier", "identifier"]) {
                    let text = node_text(node, src);
                    let sym_kind = if text.starts_with("interface ") || text.contains(" interface ") {
                        "interface"
                    } else if text.starts_with("enum class ") || text.contains(" enum class ") {
                        "enum"
                    } else {
                        "class"
                    };
                    push_sym(out, node, src, lang, sym_kind, name);
                }
            }
            "object_declaration" => {
                if let Some(name) = find_identifier(node, src, &["simple_identifier", "type_identifier", "identifier"]) {
                    push_sym(out, node, src, lang, "object", name);
                }
            }
            "interface_declaration" => {
                if let Some(name) = find_identifier(node, src, &["simple_identifier", "type_identifier", "identifier"]) {
                    push_sym(out, node, src, lang, "interface", name);
                }
            }
            "function_declaration" => {
                if let Some(name) = find_identifier(node, src, &["simple_identifier", "identifier"]) {
                    push_sym(out, node, src, lang, "function", name);
                }
            }
            _ => {}
        },
        SupportedLang::JavaScript | SupportedLang::TypeScript | SupportedLang::Tsx => match k {
            "function_declaration" => {
                if let Some(name) = find_identifier(node, src, &["identifier"]) {
                    push_sym(out, node, src, lang, "function", name);
                }
            }
            "class_declaration" => {
                if let Some(name) = find_identifier(node, src, &["type_identifier", "identifier"]) {
                    push_sym(out, node, src, lang, "class", name);
                }
            }
            "interface_declaration" => {
                if let Some(name) = find_identifier(node, src, &["type_identifier", "identifier"]) {
                    push_sym(out, node, src, lang, "interface", name);
                }
            }
            "method_definition" => {
                if let Some(name) = find_identifier(node, src, &["property_identifier", "identifier"]) {
                    push_sym(out, node, src, lang, "method", name);
                }
            }
            _ => {}
        },
        SupportedLang::Python => match k {
            "class_definition" => {
                if let Some(name) = find_identifier(node, src, &["identifier"]) {
                    push_sym(out, node, src, lang, "class", name);
                }
            }
            "function_definition" => {
                if let Some(name) = find_identifier(node, src, &["identifier"]) {
                    push_sym(out, node, src, lang, "function", name);
                }
            }
            _ => {}
        },
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        walk_node(child, src, lang, out);
    }
}

fn find_method_name_dart(node: Node<'_>, src: &[u8]) -> Option<String> {
    // Dart wraps method signatures in nested nodes (`function_signature` / `getter_signature` / etc.).
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if matches!(
            child.kind(),
            "function_signature" | "getter_signature" | "setter_signature"
        ) {
            if let Some(name) = find_identifier(child, src, &["identifier"]) {
                return Some(name);
            }
        }
        if child.kind() == "identifier" {
            let t = node_text(child, src);
            if !t.is_empty() {
                return Some(t.to_string());
            }
        }
    }
    None
}

/// In tree-sitter-dart, a `method_signature` or `function_signature` is immediately followed
/// by a sibling `function_body` node. Include that body so `end_line` spans the full method.
fn dart_body_end_line(node: Node<'_>) -> usize {
    let mut end = node.end_position().row + 1;
    let mut sib = node.next_named_sibling();
    while let Some(s) = sib {
        if s.kind() == "function_body" {
            end = s.end_position().row + 1;
            break;
        }
        if matches!(
            s.kind(),
            "method_signature"
                | "function_signature"
                | "declaration"
                | "class_definition"
                | "getter_signature"
                | "setter_signature"
        ) {
            break;
        }
        sib = s.next_named_sibling();
    }
    end
}
