use std::time::Duration;

use axum::body::Bytes;
use axum::routing::get;
use futures_util::stream;
use tokio::time::Instant;
use tower::ServiceExt;

use super::*;

async fn boom() -> &'static str {
    panic!("a page that panics")
}

async fn get_boom() -> Response {
    let pages = Router::new().route("/boom", get(boom));
    let request = Request::get("/boom").header(HOST, "127.0.0.1");
    let request = request.body(Body::empty()).unwrap();
    around(pages).oneshot(request).await.unwrap()
}

#[tokio::test]
async fn a_page_that_panics_answers_with_the_headers() {
    let reply = get_boom().await;

    assert_eq!(reply.status(), StatusCode::INTERNAL_SERVER_ERROR);
    for (name, value) in HEADERS {
        assert_eq!(reply.headers()[name], value);
    }
}

#[tokio::test(start_paused = true)]
async fn a_body_that_does_not_arrive_is_answered_408() {
    let never = stream::pending::<Result<Bytes, std::io::Error>>();
    let request = Request::post("/")
        .header(HOST, "127.0.0.1")
        .header(ORIGIN, "http://127.0.0.1")
        .body(Body::from_stream(never))
        .unwrap();
    let asked = Instant::now();

    let answered = around(Router::new()).oneshot(request);
    let answered = tokio::time::timeout(Duration::from_secs(600), answered).await;
    let reply = answered.expect("the body is waited for").unwrap();

    assert_eq!(reply.status(), StatusCode::REQUEST_TIMEOUT);
    let took = asked.elapsed();
    assert!((10..11).contains(&took.as_secs()), "{took:?}");
    let body = to_bytes(reply.into_body(), usize::MAX).await.unwrap();
    let body = String::from_utf8(body.to_vec()).unwrap();
    assert!(body.contains("took too long to arrive"), "{body}");
}
