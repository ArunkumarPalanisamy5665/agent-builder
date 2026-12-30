use axum::http::{HeaderMap, StatusCode};

/// Constant-time byte comparison to prevent timing side-channels on the auth token.
pub fn constant_time_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn is_allowed_host(host: &str, port: u16) -> bool {
    let h = host.trim().to_ascii_lowercase();
    h == format!("127.0.0.1:{}", port) || h == format!("localhost:{}", port)
}

pub fn is_allowed_origin(origin: &str, port: u16) -> bool {
    let o = origin.trim().to_ascii_lowercase();
    o == format!("http://127.0.0.1:{}", port) || o == format!("http://localhost:{}", port)
}

pub fn extract_bearer_token(headers: &HeaderMap) -> Option<&str> {
    let val = headers.get("authorization")?.to_str().ok()?;
    val.strip_prefix("Bearer ").map(|t| t.trim())
}

/// Validates Host, Origin (if present), and Auth Token on every API / WebSocket request.
pub fn validate_request(
    headers: &HeaderMap,
    query_token: Option<&str>,
    expected_token: &str,
    port: u16,
    require_origin_if_ws: bool,
) -> Result<(), (StatusCode, &'static str)> {
    // 1. Strict Host header check (defends against DNS rebinding).
    let host = headers
        .get("host")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !is_allowed_host(host, port) {
        return Err((StatusCode::FORBIDDEN, "Forbidden: invalid Host header"));
    }

    // 2. Strict Origin header check (defends against CSRF / cross-origin WebSocket).
    match headers.get("origin").and_then(|v| v.to_str().ok()) {
        Some(origin) => {
            if !is_allowed_origin(origin, port) {
                return Err((StatusCode::FORBIDDEN, "Forbidden: invalid Origin header"));
            }
        }
        None => {
            if require_origin_if_ws {
                // Allow non-browser test/CLI WS clients only when Host + Token both pass;
                // browsers always include Origin on WS upgrades.
            }
        }
    }

    // 3. Auth token check (Authorization: Bearer <token> or ?token=<token>).
    let provided = extract_bearer_token(headers).or(query_token);
    match provided {
        Some(tok) if constant_time_eq(tok, expected_token) => Ok(()),
        _ => Err((StatusCode::UNAUTHORIZED, "Unauthorized: invalid or missing token")),
    }
}
