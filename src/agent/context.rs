use crate::providers::types::ChatMessage;

/// Lightweight character-based token estimate (~4 chars per token).
pub fn estimate_tokens(text: &str) -> usize {
    text.chars().count().div_ceil(4)
}

pub fn estimate_messages_tokens(messages: &[ChatMessage]) -> usize {
    messages
        .iter()
        .map(|m| {
            let content = m.content.as_deref().map(estimate_tokens).unwrap_or(0);
            let tool_calls = m
                .tool_calls
                .as_ref()
                .map(|tcs| {
                    tcs.iter()
                        .map(|tc| estimate_tokens(&tc.function.name) + estimate_tokens(&tc.function.arguments))
                        .sum::<usize>()
                })
                .unwrap_or(0);
            content + tool_calls + 4
        })
        .sum()
}

/// Trims oversized tool outputs while preserving the head (60%) and tail (30%) plus a clear notice.
pub fn trim_tool_output(output: &str, max_chars: usize) -> String {
    let total = output.chars().count();
    if max_chars == 0 || total <= max_chars {
        return output.to_string();
    }
    let head_len = (max_chars * 6) / 10;
    let tail_len = (max_chars * 3) / 10;
    let omitted = total.saturating_sub(head_len + tail_len);

    let head: String = output.chars().take(head_len).collect();
    let tail: String = output.chars().skip(total.saturating_sub(tail_len)).collect();
    format!(
        "{}\n\n... [output trimmed: omitted {} chars of {} total to save tokens] ...\n\n{}",
        head, omitted, total, tail
    )
}

/// Compacts older verbose tool-result messages once estimated history exceeds
/// `threshold_tokens`. Always preserves the system prompt (index 0), user messages,
/// and the most recent `keep_recent` messages verbatim.
/// Returns the number of messages compacted.
pub fn compact_history_at_threshold(
    messages: &mut [ChatMessage],
    threshold_tokens: usize,
    keep_recent: usize,
) -> usize {
    if threshold_tokens == 0 || messages.len() <= keep_recent + 1 {
        return 0;
    }
    let cutoff = messages.len().saturating_sub(keep_recent);
    let mut current_tokens = estimate_messages_tokens(messages);
    if current_tokens <= threshold_tokens {
        return 0;
    }
    let mut compacted = 0usize;

    for msg in messages.iter_mut().take(cutoff).skip(1) {
        if msg.role == "tool" {
            if let Some(ref content) = msg.content {
                if content.chars().count() > 240 && !content.starts_with("[compacted tool output") {
                    let old_tokens = estimate_tokens(content);
                    let tool_name = msg.name.as_deref().unwrap_or("tool");
                    let first_line = content.lines().next().unwrap_or("").chars().take(120).collect::<String>();
                    let orig_chars = content.chars().count();
                    let replacement = format!(
                        "[compacted tool output ({}, {} chars): {}]",
                        tool_name, orig_chars, first_line
                    );
                    let new_tokens = estimate_tokens(&replacement);
                    msg.content = Some(replacement);
                    current_tokens = current_tokens.saturating_sub(old_tokens) + new_tokens;
                    compacted += 1;
                }
            }
        }
        if current_tokens <= threshold_tokens {
            break;
        }
    }

    compacted
}

/// Convenience wrapper deriving threshold from `max_budget_tokens * trigger_ratio`.
pub fn compact_history(
    messages: &mut [ChatMessage],
    max_budget_tokens: usize,
    trigger_ratio: f64,
    keep_recent: usize,
) -> usize {
    if max_budget_tokens == 0 {
        return 0;
    }
    let threshold = ((max_budget_tokens as f64) * trigger_ratio.clamp(0.2, 0.95)) as usize;
    compact_history_at_threshold(messages, threshold, keep_recent)
}
