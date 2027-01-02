//! OpenAI Chat Completions: the whole body, or chunks with a final usage one.

use serde_json::Value;

use super::{Usage, billed, set_count, set_model, set_openai_input};

pub(super) fn read(document: &Value, usage: &mut Usage, raw_total: &mut Option<u64>) {
    set_model(&mut usage.model, document);
    let counts = &document["usage"];
    set_openai_input(
        usage,
        raw_total,
        &counts["prompt_tokens"],
        &counts["prompt_tokens_details"]["cached_tokens"],
    );
    set_count(&mut usage.output, &counts["completion_tokens"]);
    billed::read(counts, usage);
}
