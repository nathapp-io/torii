//! What a reply says it was billed, as OpenRouter's do in all three formats.

use serde_json::Value;

use super::Usage;

/// More than any request costs. A larger amount is a mistake, and sums of such
/// could leave the range of the database's numbers.
const MAX_USD: f64 = 1_000_000.0;

/// Reads the `usage` object of a reply. A later cost replaces an earlier one.
pub(super) fn read(counts: &Value, usage: &mut Usage) {
    usage.billed = billed(counts).or(usage.billed);
}

/// In USD. `is_byok` marks the accounting as OpenRouter's: a `cost` alone may
/// mean something else to another service.
fn billed(counts: &Value) -> Option<f64> {
    let cost = amount(&counts["cost"])?;
    let total = match counts["is_byok"].as_bool()? {
        false => cost,
        // The provider bills its own part to the operator's key there.
        true => cost + upstream(&counts["cost_details"])?,
    };
    (total <= MAX_USD).then_some(total)
}

fn upstream(details: &Value) -> Option<f64> {
    let whole = &details["upstream_inference_cost"];
    if !whole.is_null() {
        return amount(whole);
    }
    // Chat Completions and Messages name the parts one way, Responses another.
    let part = |chat: &str, responses: &str| {
        amount(&details[chat]).or_else(|| amount(&details[responses]))
    };
    let input = part(
        "upstream_inference_prompt_cost",
        "upstream_inference_input_cost",
    )?;
    let output = part(
        "upstream_inference_completions_cost",
        "upstream_inference_output_cost",
    )?;
    Some(input + output)
}

fn amount(value: &Value) -> Option<f64> {
    value.as_f64().filter(|usd| *usd >= 0.0)
}
