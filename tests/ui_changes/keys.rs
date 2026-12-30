//! A new key, and a form that is sent twice.

use crate::common::{Canned, FakeUpstream};
use crate::operator::*;

const REPEATED: &str =
    "This form was already sent, or is too old. Nothing was changed by sending it again.";

/// Whether the key gets a request through to the provider.
async fn works(operator: &Operator, key: &str) -> u16 {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let url = operator.ui.gateway.url("/p/prov/v1/messages");
    let request = client.post(url).header("x-api-key", key).body("{}");
    request.send().await.unwrap().status().as_u16()
}

async fn over_upstream() -> (FakeUpstream, Operator) {
    let upstream = FakeUpstream::start().await;
    let toml = format!(
        "[providers.prov]\nbase_url = \"http://{}\"\n",
        upstream.addr
    );
    let operator = Operator::over(&toml).await;
    operator.account("prov", "first").await;
    (upstream, operator)
}

#[tokio::test]
async fn a_new_key_is_shown_once_and_works() {
    let (log, _guard) = capture();
    let (upstream, operator) = over_upstream().await;
    operator.project("app-one").await;
    let fields = [("label", "one-dev"), ("providers", "all")];

    let reply = operator.post("projects/app-one/new-key", &fields).await;

    assert_eq!(reply.status, 200, "{}", reply.body);
    assert_eq!(reply.header("cache-control"), Some("no-store"));
    assert_eq!(reply.header("location"), None);
    let key = key_of(&reply.body);
    assert_eq!(reply.body.matches(&key).count(), 1, "{}", reply.body);
    for text in [
        "torii cannot show it again.",
        "I have stored it",
        "Copy",
        "/assets/app.js",
    ] {
        assert!(reply.body.contains(text), "{text}: {}", reply.body);
    }
    let done = tag_with(&reply.body, "projects/app-one\" class=\"button plain\"");
    assert!(done.starts_with("<a "), "{done}");
    upstream.enqueue(Canned::new(200, &[], vec![b"{}".to_vec()]));
    assert_eq!(works(&operator, &key).await, 200);

    let id = operator.find("keys", "label", "one-dev").await.unwrap()["id"].clone();
    let later = [
        String::new(),
        "projects/app-one".to_string(),
        "accounts".to_string(),
        "usage?by=key".to_string(),
        format!("keys/{id}/edit"),
        format!("keys/{id}/replace"),
    ];
    for page in later {
        let body = operator.page(&page).await;
        assert!(!body.contains(&key), "{page}: {body}");
        assert!(!body.contains("torii_"), "{page}: {body}");
    }
    let log = log.text();
    assert!(log.contains("key created"), "{log}");
    assert!(!log.contains(&key) && !log.contains("torii_"), "{log}");
}

#[tokio::test]
async fn the_script_that_copies_is_served() {
    let operator = Operator::open().await;

    let reply = operator.ui.get("/assets/app.js", None).await;

    assert_eq!(reply.status, 200);
    let kind = reply.header("content-type").unwrap();
    assert!(kind.starts_with("text/javascript"), "{kind}");
    assert!(reply.body.contains("clipboard.writeText"), "{}", reply.body);
}

#[tokio::test]
async fn a_repeated_form_changes_nothing() {
    let (log, _guard) = capture();
    let (upstream, operator) = over_upstream().await;
    let id = operator.key("default", "one-dev", None).await;
    let action = format!("keys/{id}/replace");

    for at_once in [false, true] {
        let before = log.changes().len();
        let token = operator.token(&action).await;
        let send = || operator.send(&action, &token, &[]);
        let (first, second) = match at_once {
            true => tokio::join!(send(), send()),
            false => (send().await, send().await),
        };
        let (done, again) = match first.status {
            200 => (first, second),
            _ => (second, first),
        };

        assert_eq!((done.status, again.status), (200, 409), "{at_once}");
        assert!(again.body.contains(REPEATED), "{}", again.body);
        let lost = "If you were making or replacing a key and did not see it, \
                    replace that key again.";
        assert!(again.body.contains(lost), "{}", again.body);
        assert!(!again.body.contains("torii_"), "{}", again.body);
        assert_eq!(log.changes().len(), before + 1);
        upstream.enqueue(Canned::new(200, &[], vec![b"{}".to_vec()]));
        assert_eq!(works(&operator, &key_of(&done.body)).await, 200);
    }
}

#[tokio::test]
async fn every_page_with_a_form_carries_the_script() {
    let operator = Operator::open().await;
    let script = "<script src=\"/assets/app.js\" defer></script>";

    for page in ["", "projects/default", "accounts", "new-project"] {
        let body = operator.page(page).await;
        assert_eq!(body.matches(script).count(), 1, "{page}: {body}");
    }
    let link = operator.ui.get("/login?code=x", None).await;
    assert!(link.body.contains(script), "{}", link.body);
}
