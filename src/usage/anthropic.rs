//! Anthropic Messages: the whole body, or `message_start` then `message_delta`.

use serde_json::Value;

use super::{Usage, billed, set_count, set_model};

pub(super) fn read(document: &Value, usage: &mut Usage) {
    // `message_start` nests the message; a body and `message_delta` do not.
    let message = document.get("message").unwrap_or(document);
    set_model(&mut usage.model, message);
    let counts = &message["usage"];
    set_count(&mut usage.input, &counts["input_tokens"]);
    set_count(&mut usage.output, &counts["output_tokens"]);
    set_count(&mut usage.cache_read, &counts["cache_read_input_tokens"]);
    set_count(
        &mut usage.cache_write,
        &counts["cache_creation_input_tokens"],
    );
    billed::read(counts, usage);
}
