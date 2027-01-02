//! OpenAI Responses: the whole body, or the `response` of a stream event.

use serde_json::Value;

use super::{Usage, billed, set_count, set_model, set_openai_input};

pub(super) fn read(document: &Value, usage: &mut Usage, raw_total: &mut Option<u64>) {
    let response = document.get("response").unwrap_or(document);
    set_model(&mut usage.model, response);
    let counts = &response["usage"];
    set_openai_input(
        usage,
        raw_total,
        &counts["input_tokens"],
        &counts["input_tokens_details"]["cached_tokens"],
    );
    set_count(&mut usage.output, &counts["output_tokens"]);
    billed::read(counts, usage);
}
