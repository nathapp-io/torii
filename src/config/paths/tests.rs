use axum::http::Method;

use super::*;

fn allowed(entries: &[&str]) -> AllowPaths {
    let entries = entries.iter().map(|entry| entry.to_string()).collect();
    read(Some(entries)).unwrap()
}

#[test]
fn without_the_setting_every_path_is_allowed() {
    let every = read(None).unwrap();

    assert!(every.is_every());
    assert!(every.allows(&Method::DELETE, "v1/files/file-1"));
}

#[test]
fn inference_is_the_calls_that_run_a_model_and_the_list_of_models() {
    let inference = allowed(&["inference"]);
    assert!(!inference.is_every());
    let cases = [
        (Method::POST, "v1/messages", true),
        (Method::POST, "messages", true),
        (Method::POST, "v1/messages/", true),
        (Method::POST, "v1/messages/count_tokens", true),
        (Method::POST, "zen/go/v1/chat/completions", true),
        (Method::POST, "v1beta/openai/chat/completions", true),
        (Method::POST, "v1/responses", true),
        (Method::POST, "v1/responses/input_tokens", true),
        (Method::POST, "v1/embeddings", true),
        (Method::GET, "v1/models", true),
        (Method::POST, "v1/responses/compact", true),
        (Method::POST, "backend-api/codex/responses", true),
        (Method::POST, "backend-api/codex/responses/compact", true),
        (Method::GET, "backend-api/codex/models", true),
        // Other calls to the same places read or change what is stored.
        (Method::GET, "v1/messages", false),
        (Method::GET, "v1/responses", false),
        (Method::DELETE, "v1/responses/x", false),
        (Method::GET, "v1/responses/x", false),
        (Method::POST, "v1/responses/x/cancel", false),
        (Method::GET, "v1/chat/completions", false),
        (Method::POST, "v1/messages/batches", false),
        (Method::DELETE, "v1/models/x", false),
        (Method::POST, "v1/models", false),
        (Method::GET, "v1/files", false),
        (Method::POST, "v1/files", false),
        (Method::POST, "v1/fine_tuning/jobs", false),
        (Method::POST, "v1/audio/speech", false),
        // The same words below something stored are not a model's call.
        (Method::POST, "v1/threads/x/messages", false),
        (Method::POST, "v1/conversations/x/responses", false),
        (Method::GET, "v1/organization/models", false),
        (Method::POST, "api/paas/v4/chat/completions", true),
        (Method::POST, "openai/chat/completions", true),
        (Method::POST, "video/chat/completions", false),
        (Method::POST, "v/messages", false),
        // Whole segments, as they are written.
        (Method::POST, "v1/xmessages", false),
        (Method::POST, "v1/completions", false),
        (Method::POST, "v1/xchat/completions", false),
        (Method::POST, "v1/Messages", false),
        (Method::POST, "v1/files%3Fx=/messages;x", false),
        (Method::POST, "v1/messages%20", false),
        (Method::POST, "", false),
    ];
    for (method, path, passes) in cases {
        assert_eq!(inference.allows(&method, path), passes, "{method} {path}");
    }
}

#[test]
fn a_prefix_is_whole_segments_and_may_have_a_method() {
    let some = allowed(&["POST v1/audio", "/v1/files/", "inference"]);
    let cases = [
        (Method::POST, "v1/audio/speech", true),
        (Method::POST, "v1/audio", true),
        (Method::GET, "v1/audio/speech", false),
        (Method::POST, "v1/audiobooks", false),
        (Method::POST, "x/v1/audio", false),
        (Method::DELETE, "v1/files/file-1", true),
        (Method::GET, "v1/files/", true),
        (Method::POST, "v1/chat/completions", true),
        (Method::GET, "v1/batches", false),
        // Some servers cut a segment at the semicolon, and then go up.
        (Method::POST, "v1/audio/..;/files", false),
        (Method::POST, "v1/audio/..;x=1/files", false),
        (Method::POST, "v1/audio/..%3B/files", false),
        (Method::POST, "v1/audio/.%3bx/files", false),
        (Method::POST, "v1/audio/a..;b/c", true),
    ];
    for (method, path, passes) in cases {
        assert_eq!(some.allows(&method, path), passes, "{method} {path}");
    }
}

#[test]
fn an_entry_that_can_match_nothing_is_refused() {
    let entries: [&[&str]; 16] = [
        &[],
        &[""],
        &["/"],
        &["POST"],
        &["POST "],
        &["post v1/audio"],
        &["TRACE v1/audio"],
        &["POST v1/audio GET"],
        &["v1/../files"],
        &["v1//files"],
        &["v1/audio?x=1"],
        &["https://example.test/v1"],
        &["Inference"],
        &["POST inference"],
        &["/inference"],
        &["v1/*"],
    ];
    for list in entries {
        let list = list.iter().map(|entry| entry.to_string()).collect();
        assert!(read(Some(list)).is_err());
    }
}
