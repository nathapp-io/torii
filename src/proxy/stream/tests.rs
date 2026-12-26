use std::io::{Error, Result};
use std::sync::mpsc::{Receiver, channel};

use futures_util::{StreamExt, stream};

use super::*;
use crate::wire::Wire;

fn reply(parts: Vec<Result<&'static str>>, then_stall: bool) -> reqwest::Response {
    let tail = if then_stall {
        stream::pending().left_stream()
    } else {
        stream::empty().right_stream()
    };
    let body = reqwest::Body::wrap_stream(stream::iter(parts).chain(tail));
    axum::http::Response::new(body).into()
}

fn tee(upstream: reqwest::Response) -> (Body, Receiver<Finished>) {
    let (sender, receiver) = channel();
    let tap = UsageTap::new(Wire::AnthropicMessages, Some("application/json"), None);
    let body = tee_body(upstream, tap, move |finished| {
        sender.send(finished).unwrap();
    });
    (body, receiver)
}

/// The one report of how the reply ended.
fn ending(receiver: &Receiver<Finished>) -> Finished {
    let finished = receiver.try_recv().unwrap();
    assert!(receiver.try_recv().is_err());
    finished
}

#[tokio::test]
async fn a_reply_the_provider_ends_is_completed_and_read() {
    let parts = vec![Ok("{\"usage\":{\"input_tok"), Ok("ens\":3}}")];
    let (body, receiver) = tee(reply(parts, false));

    let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();

    assert_eq!(bytes, "{\"usage\":{\"input_tokens\":3}}");
    let finished = ending(&receiver);
    assert!(finished.completed);
    assert_eq!(finished.usage.input, Some(3));
}

#[tokio::test]
async fn a_reply_of_known_length_is_completed_without_a_final_poll() {
    let upstream = axum::http::Response::new(reqwest::Body::from("{}")).into();
    let (mut body, receiver) = tee(upstream);
    assert_eq!(body.size_hint().exact(), Some(2));

    let frame = std::future::poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await;
    assert_eq!(frame.unwrap().unwrap().into_data().unwrap(), "{}");
    drop(body);

    assert!(ending(&receiver).completed);
}

#[tokio::test]
async fn an_empty_reply_is_completed_without_any_poll() {
    let (body, receiver) = tee(axum::http::Response::new(reqwest::Body::from("")).into());
    drop(body);

    assert!(ending(&receiver).completed);
}

#[tokio::test]
async fn a_broken_reply_is_not_completed() {
    let parts = vec![Ok("{"), Err(Error::other("gone"))];
    let (body, receiver) = tee(reply(parts, false));

    assert!(axum::body::to_bytes(body, usize::MAX).await.is_err());
    assert!(!ending(&receiver).completed);
}

#[tokio::test]
async fn a_reply_the_caller_abandons_is_not_completed() {
    let (body, receiver) = tee(reply(vec![Ok("{")], true));
    assert!(receiver.try_recv().is_err());

    drop(body);

    assert!(!ending(&receiver).completed);
}

#[tokio::test]
async fn a_silent_provider_is_cut_and_not_completed() {
    let mut upstream = reply(vec![Ok("{")], true);
    let idle = IdleTimeout(Duration::from_millis(50));
    upstream.extensions_mut().insert(idle);
    let (body, receiver) = tee(upstream);

    let error = axum::body::to_bytes(body, usize::MAX).await.unwrap_err();

    assert!(error.to_string().contains("idle timeout"), "{error}");
    assert!(!ending(&receiver).completed);
}
