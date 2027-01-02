use std::sync::Arc;

use super::*;
use crate::proxy::Load;
use crate::wire::Wire;

const SSE: Option<&str> = Some("text/event-stream; charset=utf-8");
const JSON: Option<&str> = Some("application/json");

const ANTHROPIC_STREAM: &str = r#"event: message_start
data: {"type":"message_start","message":{"id":"msg_1","type":"message","role":"assistant","model":"claude-x","content":[],"stop_reason":null,"usage":{"input_tokens":12,"cache_read_input_tokens":900,"cache_creation_input_tokens":30,"output_tokens":1}}}

event: content_block_start
data: {"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}

event: ping
data: {"type":"ping"}

event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hi €"}}

event: content_block_stop
data: {"type":"content_block_stop","index":0}

event: message_delta
data: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":57}}

event: message_stop
data: {"type":"message_stop"}

"#;

const ANTHROPIC_BODY: &str = r#"{"id":"msg_1","type":"message","role":"assistant","model":"claude-x","content":[{"type":"text","text":"Hi"}],"usage":{"input_tokens":12,"output_tokens":57,"cache_read_input_tokens":900,"cache_creation_input_tokens":30}}"#;

const CHAT_STREAM: &str = r#"data: {"id":"c1","object":"chat.completion.chunk","model":"m","choices":[{"index":0,"delta":{"content":"Hi"}}],"usage":null}

data: not json

data: {"id":"c1","object":"chat.completion.chunk","model":"m","choices":[],"usage":{"prompt_tokens":1000,"completion_tokens":40,"prompt_tokens_details":{"cached_tokens":800}}}

data: [DONE]

"#;

const CHAT_STREAM_NO_USAGE: &str = r#"data: {"model":"","choices":[]}

data: {"model":"m","choices":[{"index":0,"delta":{"content":"Hi"}}]}

data: {"model":"later","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}

data: [DONE]

"#;

const CHAT_BODY: &str = r#"{"object":"chat.completion","model":"m","choices":[],"usage":{"prompt_tokens":5,"completion_tokens":2,"prompt_tokens_details":{"cached_tokens":9}}}"#;

const RESPONSES_STREAM: &str = r#"event: response.created
data: {"type":"response.created","response":{"id":"r1","model":"gpt-x","status":"in_progress","usage":null}}

event: response.output_text.delta
data: {"type":"response.output_text.delta","delta":"Hi"}

event: response.completed
data: {"type":"response.completed","response":{"id":"r1","model":"gpt-x","status":"completed","usage":{"input_tokens":500,"input_tokens_details":{"cached_tokens":120},"output_tokens":33,"total_tokens":533}}}

"#;

const RESPONSES_BODY: &str = r#"{"id":"r1","object":"response","model":"gpt-x","output":[],"usage":{"input_tokens":500,"input_tokens_details":{"cached_tokens":120},"output_tokens":33}}"#;

fn tap(wire: Wire, content_type: Option<&str>, chunks: &[&[u8]]) -> Usage {
    let mut tap = UsageTap::new(wire, content_type, None);
    for chunk in chunks {
        tap.feed(chunk);
    }
    tap.finish()
}

fn usage(model: &str, input: u64, output: u64, read: u64, write: Option<u64>) -> Usage {
    Usage {
        model: Some(model.to_string()),
        input: Some(input),
        output: Some(output),
        cache_read: Some(read),
        cache_write: write,
        billed: None,
    }
}

#[test]
fn anthropic_stream() {
    let got = tap(Wire::AnthropicMessages, SSE, &[ANTHROPIC_STREAM.as_bytes()]);
    assert_eq!(got, usage("claude-x", 12, 57, 900, Some(30)));
}

#[test]
fn anthropic_later_fields_replace_and_absent_fields_stay() {
    let stream = concat!(
        "data: {\"message\":{\"model\":\"claude-x\",\"usage\":",
        "{\"input_tokens\":12,\"output_tokens\":1,\"cache_read_input_tokens\":900}}}\n\n",
        "data: {\"usage\":{\"input_tokens\":20,\"output_tokens\":5,",
        "\"cache_read_input_tokens\":null}}\n\n",
        "data: {\"usage\":{\"output_tokens\":57}}\n\n",
    );
    let got = tap(Wire::AnthropicMessages, SSE, &[stream.as_bytes()]);
    assert_eq!(got, usage("claude-x", 20, 57, 900, None));
}

#[test]
fn anthropic_json_body() {
    let (head, tail) = ANTHROPIC_BODY.as_bytes().split_at(40);
    let got = tap(Wire::AnthropicMessages, JSON, &[head, tail]);
    assert_eq!(got, usage("claude-x", 12, 57, 900, Some(30)));
    let got = tap(Wire::AnthropicMessages, None, &[ANTHROPIC_BODY.as_bytes()]);
    assert_eq!(got, usage("claude-x", 12, 57, 900, Some(30)));
}

#[test]
fn openai_chat_stream_with_final_usage_chunk() {
    let got = tap(Wire::OpenAiChat, SSE, &[CHAT_STREAM.as_bytes()]);
    assert_eq!(got, usage("m", 200, 40, 800, None));
}

#[test]
fn openai_chat_stream_without_usage_is_unknown() {
    let got = tap(Wire::OpenAiChat, SSE, &[CHAT_STREAM_NO_USAGE.as_bytes()]);
    let expected = Usage {
        model: Some("m".to_string()),
        ..Usage::default()
    };
    assert_eq!(got, expected);
}

#[test]
fn openai_chat_input_saturates_at_zero() {
    let got = tap(Wire::OpenAiChat, JSON, &[CHAT_BODY.as_bytes()]);
    assert_eq!(got, usage("m", 0, 2, 9, None));
}

#[test]
fn openai_chat_second_usage_report_without_cache_details_does_not_double_count() {
    let stream = concat!(
        "data: {\"usage\":{\"prompt_tokens\":1000,",
        "\"prompt_tokens_details\":{\"cached_tokens\":800}}}\n\n",
        "data: {\"usage\":{\"prompt_tokens\":1000}}\n\n",
    );
    let got = tap(Wire::OpenAiChat, SSE, &[stream.as_bytes()]);
    assert_eq!(got.input, Some(200));
    assert_eq!(got.cache_read, Some(800));
}

#[test]
fn openai_responses_second_usage_report_without_cache_details_does_not_double_count() {
    let stream = concat!(
        "data: {\"response\":{\"usage\":{\"input_tokens\":1000,",
        "\"input_tokens_details\":{\"cached_tokens\":800}}}}\n\n",
        "data: {\"response\":{\"usage\":{\"input_tokens\":1000}}}\n\n",
    );
    let got = tap(Wire::OpenAiResponses, SSE, &[stream.as_bytes()]);
    assert_eq!(got.input, Some(200));
    assert_eq!(got.cache_read, Some(800));
}

/// Tokens written to the cache are part of the input total too, and apart from
/// those read from it.
#[test]
fn openai_cache_writes_are_counted_apart_from_the_input() {
    let chat = concat!(
        "{\"model\":\"m\",\"usage\":{\"prompt_tokens\":12000,\"completion_tokens\":5,",
        "\"prompt_tokens_details\":{\"cached_tokens\":4000,\"cache_write_tokens\":7000}}}",
    );
    let responses = concat!(
        "{\"model\":\"m\",\"usage\":{\"input_tokens\":12000,\"output_tokens\":5,",
        "\"input_tokens_details\":{\"cached_tokens\":4000,\"cache_write_tokens\":7000}}}",
    );
    for (wire, body) in [(Wire::OpenAiChat, chat), (Wire::OpenAiResponses, responses)] {
        let got = tap(wire, JSON, &[body.as_bytes()]);
        assert_eq!(got, usage("m", 1000, 5, 4000, Some(7000)), "{wire:?}");
    }
}

#[test]
fn a_later_openai_report_without_cache_writes_does_not_count_them_twice() {
    let stream = concat!(
        "data: {\"usage\":{\"prompt_tokens\":1000,",
        "\"prompt_tokens_details\":{\"cache_write_tokens\":800}}}\n\n",
        "data: {\"usage\":{\"prompt_tokens\":1000}}\n\n",
    );
    let got = tap(Wire::OpenAiChat, SSE, &[stream.as_bytes()]);
    assert_eq!(got.input, Some(200));
    assert_eq!(got.cache_write, Some(800));
}

#[test]
fn openai_cache_counts_above_the_input_total_leave_no_input() {
    let body = concat!(
        "{\"usage\":{\"prompt_tokens\":5,",
        "\"prompt_tokens_details\":{\"cached_tokens\":4,\"cache_write_tokens\":4}}}",
    );
    let got = tap(Wire::OpenAiChat, JSON, &[body.as_bytes()]);
    assert_eq!(got.input, Some(0));
}

#[test]
fn openai_responses_stream_completed_event() {
    let got = tap(Wire::OpenAiResponses, SSE, &[RESPONSES_STREAM.as_bytes()]);
    assert_eq!(got, usage("gpt-x", 380, 33, 120, None));
}

#[test]
fn openai_responses_json_body() {
    let got = tap(Wire::OpenAiResponses, JSON, &[RESPONSES_BODY.as_bytes()]);
    assert_eq!(got, usage("gpt-x", 380, 33, 120, None));
}

#[test]
fn chunk_boundary_inside_a_multibyte_character() {
    let bytes = ANTHROPIC_STREAM.as_bytes();
    let start = ANTHROPIC_STREAM.find('€').unwrap();
    let whole = tap(Wire::AnthropicMessages, SSE, &[bytes]);
    for at in [start + 1, start + 2] {
        let (head, tail) = bytes.split_at(at);
        assert_eq!(tap(Wire::AnthropicMessages, SSE, &[head, tail]), whole);
    }
}

#[test]
fn content_type_matches_on_the_media_type_only() {
    let content_type = Some("Text/Event-Stream ;charset=UTF-8");
    let got = tap(Wire::OpenAiChat, content_type, &[CHAT_STREAM.as_bytes()]);
    assert_eq!(got, usage("m", 200, 40, 800, None));
    let content_type = Some("text/event-stream-x");
    let got = tap(Wire::OpenAiChat, content_type, &[CHAT_STREAM.as_bytes()]);
    assert_eq!(got, Usage::default());
}

#[test]
fn identity_encoding_is_read() {
    let mut tap = UsageTap::new(Wire::OpenAiChat, SSE, Some("Identity"));
    tap.feed(CHAT_STREAM.as_bytes());
    assert_eq!(tap.finish(), usage("m", 200, 40, 800, None));
}

#[test]
fn compressed_or_opaque_or_garbage_never_panics_and_is_default() {
    let mut compressed = UsageTap::new(Wire::OpenAiChat, SSE, Some("gzip"));
    compressed.feed(CHAT_STREAM.as_bytes());
    assert_eq!(compressed.finish(), Usage::default());

    let got = tap(Wire::Opaque, JSON, &[ANTHROPIC_BODY.as_bytes()]);
    assert_eq!(got, Usage::default());

    let garbage: Vec<u8> = (0..4096u32).map(|i| (i * 131 % 251) as u8).collect();
    let truncated = &ANTHROPIC_BODY.as_bytes()[..ANTHROPIC_BODY.len() - 3];
    let deep = "[".repeat(100_000);
    let wires = [
        Wire::AnthropicMessages,
        Wire::OpenAiChat,
        Wire::OpenAiResponses,
    ];
    for wire in wires {
        for content_type in [SSE, JSON] {
            for bytes in [garbage.as_slice(), truncated, deep.as_bytes(), b""] {
                assert_eq!(tap(wire, content_type, &[bytes]), Usage::default());
            }
        }
    }
}

#[test]
fn json_body_over_8mb_is_default() {
    let mut body = ANTHROPIC_BODY.as_bytes().to_vec();
    body.resize(8_388_608, b' ');
    let got = tap(Wire::AnthropicMessages, JSON, &[&body]);
    assert_eq!(got, usage("claude-x", 12, 57, 900, Some(30)));
    let got = tap(Wire::AnthropicMessages, JSON, &[&body, b" "]);
    assert_eq!(got, Usage::default());
}

/// Some servers name no type for a stream.
#[test]
fn a_reply_without_a_content_type_is_read_by_its_first_character() {
    let done = r#"{"type":"response.completed","response":{"model":"m","usage":{"input_tokens":18,"output_tokens":6}}}"#;
    let stream = format!("\r\nevent: response.completed\ndata: {done}\n\n");
    let body = r#" {"model":"m","usage":{"input_tokens":18,"output_tokens":6}}"#;

    for reply in [stream.as_str(), body] {
        for size in [1, 7, reply.len()] {
            let mut tap = UsageTap::new(Wire::OpenAiResponses, None, None);
            for chunk in reply.as_bytes().chunks(size) {
                tap.feed(chunk);
            }
            let usage = tap.finish();
            assert_eq!(usage.model.as_deref(), Some("m"), "{size}: {reply}");
            assert_eq!((usage.input, usage.output), (Some(18), Some(6)));
        }
    }
}

/// What each wire's reader makes of the `usage` object in a whole reply.
fn billed(usage: &str) -> [Option<f64>; 3] {
    let body = format!(r#"{{"model":"m","usage":{usage}}}"#);
    let wires = [
        Wire::OpenAiChat,
        Wire::OpenAiResponses,
        Wire::AnthropicMessages,
    ];
    wires.map(|wire| tap(wire, JSON, &[body.as_bytes()]).billed)
}

#[test]
fn a_billed_cost_is_read_on_every_wire() {
    let paid = r#"{"cost":0.25,"is_byok":false,"cost_details":{"upstream_inference_cost":0.25}}"#;
    assert_eq!(billed(paid), [Some(0.25); 3]);
    let free = r#"{"cost":0,"is_byok":false}"#;
    assert_eq!(billed(free), [Some(0.0); 3]);
}

/// With the operator's own provider key, the provider bills its part itself.
#[test]
fn a_billed_cost_with_an_own_key_includes_what_the_provider_bills() {
    let whole = r#"{"cost":0.25,"is_byok":true,"cost_details":{"upstream_inference_cost":1.5}}"#;
    let chat_parts = r#"{"cost":0.25,"is_byok":true,"cost_details":{"upstream_inference_cost":null,
        "upstream_inference_prompt_cost":1.0,"upstream_inference_completions_cost":0.5}}"#;
    let responses_parts = r#"{"cost":0.25,"is_byok":true,"cost_details":{
        "upstream_inference_cost":null,"upstream_inference_input_cost":1.0,
        "upstream_inference_output_cost":0.5}}"#;
    for usage in [whole, chat_parts, responses_parts] {
        assert_eq!(billed(usage), [Some(1.75); 3], "{usage}");
    }
}

#[test]
fn a_cost_that_is_not_plainly_what_was_billed_is_left_out() {
    let unclear = [
        r#"{"prompt_tokens":1}"#,
        // Another service may mean something else by `cost`.
        r#"{"cost":0.25}"#,
        r#"{"cost":0.25,"is_byok":null}"#,
        r#"{"cost":null,"is_byok":false}"#,
        r#"{"cost":-1,"is_byok":false}"#,
        r#"{"cost":"0.25","is_byok":false}"#,
        r#"{"cost":0.25,"is_byok":true}"#,
        r#"{"cost":0.25,"is_byok":true,"cost_details":{"upstream_inference_cost":null}}"#,
        r#"{"cost":0.25,"is_byok":true,"cost_details":{"upstream_inference_cost":-1}}"#,
        r#"{"cost":1e308,"is_byok":true,"cost_details":{"upstream_inference_cost":1e308}}"#,
        r#"{"cost":1000001,"is_byok":false}"#,
    ];
    for usage in unclear {
        assert_eq!(billed(usage), [None; 3], "{usage}");
    }
}

#[test]
fn a_billed_cost_in_a_stream_outlives_a_later_report_without_one() {
    let stream = concat!(
        "data: {\"usage\":{\"cost\":0.1,\"is_byok\":false}}\n\n",
        "data: {\"usage\":{\"cost\":0.2,\"is_byok\":false}}\n\n",
        "data: {\"usage\":{\"prompt_tokens\":1000}}\n\n",
    );
    let got = tap(Wire::OpenAiChat, SSE, &[stream.as_bytes()]);
    assert_eq!((got.billed, got.input), (Some(0.2), Some(1000)));
}

#[test]
fn a_billed_cost_is_read_from_the_last_event_of_the_other_streams() {
    let responses = r#"data: {"type":"response.created","response":{"model":"m","usage":null}}

data: {"type":"response.completed","response":{"model":"m","usage":{"input_tokens":8,"output_tokens":5,"cost":0.25,"is_byok":false}}}

"#;
    let messages = r#"data: {"type":"message_start","message":{"model":"m","usage":{"input_tokens":12,"output_tokens":0}}}

data: {"type":"message_delta","usage":{"output_tokens":4,"cost":0.25,"is_byok":false}}

data: {"type":"message_stop"}

"#;
    for (wire, stream) in [
        (Wire::OpenAiResponses, responses),
        (Wire::AnthropicMessages, messages),
    ] {
        let got = tap(wire, SSE, &[stream.as_bytes()]);
        assert_eq!(got.billed, Some(0.25), "{stream}");
    }
}

/// A provider may close the stream right after its last event, or within the
/// line that ends it.
#[test]
fn the_last_event_of_a_stream_needs_no_blank_line() {
    for end in ["", "\n", "\r", "\r\n", "\n\n"] {
        let last = r#"data: {"model":"m","usage":{"prompt_tokens":9,"completion_tokens":5}}"#;
        let stream = format!("data: {{\"model\":\"m\"}}\n\n{last}{end}");

        let got = tap(Wire::OpenAiChat, SSE, &[stream.as_bytes()]);

        assert_eq!((got.input, got.output), (Some(9), Some(5)), "{end:?}");
    }
}

#[test]
fn an_event_that_is_cut_short_counts_nothing() {
    let stream = r#"data: {"model":"m","usage":{"prompt_tokens":90,"completion_tokens":57}}"#;
    for cut in 0..stream.len() {
        let got = tap(Wire::OpenAiChat, SSE, &[&stream.as_bytes()[..cut]]);

        assert_eq!(got, Usage::default(), "{}", &stream[..cut]);
    }
}

#[test]
fn a_byte_order_mark_before_the_reply_is_passed_over() {
    let body = format!("\u{feff}{ANTHROPIC_BODY}");
    let stream = format!(
        "\u{feff}{}",
        ANTHROPIC_STREAM.replace("event: message_start\n", "")
    );
    for (text, kind) in [
        (&body, JSON),
        (&body, None),
        (&stream, SSE),
        (&stream, None),
    ] {
        let bytes: Vec<&[u8]> = text.as_bytes().chunks(1).collect();
        for chunks in [&[text.as_bytes()][..], &bytes] {
            let got = tap(Wire::AnthropicMessages, kind, chunks);

            assert_eq!(got.input, Some(12), "{kind:?}");
            assert_eq!(got.output, Some(57), "{kind:?}");
        }
    }
}

#[test]
fn a_body_is_read_within_the_memory_there_is_and_gives_it_back() {
    let load = Arc::new(Load::default());
    let whole = format!("{}{CHAT_BODY}", " ".repeat(UNCOUNTED_BYTES));
    let whole = whole.as_bytes();
    let counted = CHAT_BODY.len() as u64;
    let tap = |budget| {
        let kept = load.for_reply(1, budget, budget);
        UsageTap::new(Wire::OpenAiChat, JSON, None).within(kept)
    };

    let mut fits = tap(counted);
    fits.feed(whole);
    assert_eq!(load.reply_bytes(), counted);
    assert_eq!(fits.finish().output, Some(2));
    assert_eq!(load.reply_bytes(), 0);

    let mut too_much = tap(counted - 1);
    for part in whole.chunks(1000) {
        too_much.feed(part);
    }
    // Nothing is held for what is not read any more.
    assert_eq!(load.reply_bytes(), 0);
    assert_eq!(too_much.finish(), Usage::default());
}

#[test]
fn a_body_has_no_more_memory_than_it_counts() {
    let load = Arc::new(Load::default());
    let kept = load.for_reply(1, 1 << 20, 1 << 20);
    let mut tap = UsageTap::new(Wire::OpenAiChat, JSON, None).within(kept);

    for _ in 0..100 {
        tap.feed(&[b' '; 1000]);
    }

    let Source::Body(body) = &tap.source else {
        panic!("it is not read");
    };
    let counted = body.capacity() - UNCOUNTED_BYTES;
    assert_eq!(load.reply_bytes(), counted as u64);
}

/// Else a key could fill the memory to have the rest of its use not counted.
#[test]
fn a_small_body_is_read_when_no_memory_is_left() {
    let load = Arc::new(Load::default());
    let mut tap = UsageTap::new(Wire::OpenAiChat, JSON, None).within(load.for_reply(1, 0, 0));

    for part in CHAT_BODY.as_bytes().chunks(10) {
        tap.feed(part);
    }

    assert_eq!(tap.finish().output, Some(2));
}

#[test]
fn late_openai_cache_details_are_deducted_from_the_last_total() {
    let chat = r#"data: {"usage":{"prompt_tokens":1000}}

data: {"usage":{"prompt_tokens_details":{"cached_tokens":800}}}

"#;
    let responses = r#"data: {"response":{"usage":{"input_tokens":1000}}}

data: {"response":{"usage":{"input_tokens_details":{"cached_tokens":800}}}}"#;
    for (wire, stream) in [(Wire::OpenAiChat, chat), (Wire::OpenAiResponses, responses)] {
        let got = tap(wire, SSE, &[stream.as_bytes()]);
        assert_eq!(
            (got.input, got.cache_read),
            (Some(200), Some(800)),
            "{wire:?}"
        );
    }
}

#[test]
fn unfinished_events_share_the_reply_budget_and_release_it_on_dispatch() {
    let load = Arc::new(Load::default());
    let budget = 1 << 18;
    let tap = |key| {
        UsageTap::new(Wire::OpenAiChat, None, None).within(load.for_reply(key, budget, budget))
    };
    let large = format!("data: {}{CHAT_BODY}\n", " ".repeat(1 << 18));
    let mut first = tap(1);
    first.feed(large.as_bytes());
    assert!(load.reply_bytes() > budget / 2);
    let mut second = tap(2);
    second.feed(large.as_bytes());
    second.feed(b"\ndata: {\"usage\":{\"prompt_tokens\":9}}\n\n");
    let got = second.finish();
    assert_eq!((got.input, got.output), (Some(9), None));
    first.feed(b"\n");
    assert_eq!(load.reply_bytes(), 0);
    assert_eq!(first.finish().output, Some(2));
}
