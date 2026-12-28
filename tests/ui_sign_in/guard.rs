//! What every request meets before a page sees it.

use crate::common::ui::*;

const CSP: &str = "default-src 'none'; style-src 'self'; script-src 'self'; \
    img-src 'self'; form-action 'self'; base-uri 'none'; frame-ancestors 'none'";

const HEADERS: [(&str, &str); 7] = [
    ("content-security-policy", CSP),
    ("referrer-policy", "same-origin"),
    ("cache-control", "no-store"),
    ("x-content-type-options", "nosniff"),
    ("x-frame-options", "DENY"),
    ("cross-origin-resource-policy", "same-origin"),
    ("cross-origin-opener-policy", "same-origin"),
];

#[tokio::test]
async fn a_foreign_host_is_refused() {
    let ui = Ui::open().await;
    let session = ui.sign_in().await;
    let code = ui.code().await;
    let good = ui.host();
    let login = format!("/login?code={code}");
    let targets = ["/", &login, "/assets/app.css", &session.path, "/nothing"];
    let hosts = [
        "example.com",
        "example.com:80",
        "127.0.0.1.example.com",
        "localhost.example.com",
        "localhost.",
        "127.0.0.1@example.com",
        "example.com@127.0.0.1",
        "127.0.0.1:",
        "127.0.0.1:+80",
        "127.0.0.1:65536",
        "127.0.0.1:80:80",
        "0.0.0.0",
        "192.168.0.1",
        "2130706433",
        "::1",
        "[::2]",
        "[127.0.0.1]",
        "[::1]x",
        "",
    ];

    for target in targets {
        for host in hosts {
            let headers = [("host", host), ("cookie", session.cookie.as_str())];
            let reply = ui.send("GET", target, &headers, "").await;
            assert_eq!(reply.status, 403, "{host:?} {target}");
        }
        let none = ui.send("GET", target, &[], "").await;
        let two = [("host", good.as_str()), ("host", good.as_str())];
        let two = ui.send("GET", target, &two, "").await;
        let absolute = format!("http://{good}{target}");
        let absolute = ui.send("GET", &absolute, &[("host", &good)], "").await;
        let old = format!("GET {target} HTTP/1.0\r\n\r\n");
        let old = exchange(ui.address, old.as_bytes()).await;
        for reply in [none, two, absolute, old] {
            assert_eq!(reply.status, 403, "{target}");
        }
    }
    // A foreign host cannot use a code either.
    let headers = [("host", "example.com"), ("origin", "http://example.com")];
    let body = format!("code={code}");
    let reply = ui.send("POST", "/login", &headers, &body).await;
    assert_eq!(reply.status, 403);
    assert_eq!(ui.login(&code).await.status, 303);
}

#[tokio::test]
async fn loopback_hosts_with_any_port_are_fine() {
    let ui = Ui::open().await;
    let hosts = [
        "127.0.0.1",
        "127.0.0.1:9999",
        "127.0.0.2:1",
        "[::1]",
        "[::1]:8061",
        "localhost",
        "localhost:8061",
        "LocalHost:8061",
    ];

    for host in hosts {
        let reply = ui.send("GET", "/login", &[("host", host)], "").await;
        assert_eq!(reply.status, 200, "{host}");
        // A tunnel's address is the page's own origin too.
        let origin = format!("http://{host}");
        let form = ("content-type", "application/x-www-form-urlencoded");
        let headers = [("host", host), ("origin", origin.as_str()), form];
        let reply = ui.send("POST", "/login", &headers, "code=x").await;
        assert_eq!(reply.status, 401, "{host}");
    }
}

#[tokio::test]
async fn a_post_needs_its_own_origin() {
    let ui = Ui::open().await;
    let code = ui.code().await;
    let host = ui.host();
    let own = ui.origin();
    let port = ui.address.port();
    let other_port = format!("http://127.0.0.1:{}", port.wrapping_add(1));
    let https = format!("https://{host}");
    let slash = format!("{own}/");
    let other_name = format!("http://localhost:{port}");
    let origins = [
        "null",
        "http://example.com",
        "http://127.0.0.1",
        &other_port,
        &https,
        &slash,
        &other_name,
    ];
    let body = format!("code={code}");
    let form = ("content-type", "application/x-www-form-urlencoded");

    for origin in origins {
        let headers = [("host", host.as_str()), ("origin", origin), form];
        let reply = ui.send("POST", "/login", &headers, &body).await;
        assert_eq!(reply.status, 403, "{origin}");
    }
    let none = [("host", host.as_str()), form];
    assert_eq!(ui.send("POST", "/login", &none, &body).await.status, 403);
    let two = [
        ("host", host.as_str()),
        ("origin", own.as_str()),
        ("origin", own.as_str()),
        form,
    ];
    assert_eq!(ui.send("POST", "/login", &two, &body).await.status, 403);
    for method in ["PUT", "DELETE", "PATCH", "OPTIONS", "TRACE", "BREW"] {
        let reply = ui.send(method, "/login", &none, "").await;
        assert_eq!(reply.status, 403, "{method}");
    }
    assert_eq!(ui.login(&code).await.status, 303);
}

#[tokio::test]
async fn every_reply_carries_the_headers() {
    let ui = Ui::open().await;
    let session = ui.sign_in().await;
    let inside = format!("{}nothing", session.path);
    let cookie = Some(session.cookie.as_str());
    let host = ui.host();
    let origin = ui.origin();
    let own = [("host", host.as_str()), ("origin", origin.as_str())];
    let large = "x".repeat(64 * 1024 + 1);
    let chunked = format!(
        "POST /login HTTP/1.1\r\nhost: {host}\r\norigin: {origin}\r\n\
         transfer-encoding: chunked\r\nconnection: close\r\n\r\n\
         {:x}\r\n{large}\r\n0\r\n\r\n",
        large.len()
    );
    let star = format!("OPTIONS * HTTP/1.1\r\nhost: {host}\r\nconnection: close\r\n\r\n");
    let replies = [
        (200, ui.get("/login", None).await),
        (200, ui.get("/assets/app.css", None).await),
        (200, ui.get(&session.path, cookie).await),
        (303, ui.login(&ui.code().await).await),
        (401, ui.get("/", None).await),
        (401, ui.login("x").await),
        // The one with no host.
        (403, ui.send("GET", "/", &[], "").await),
        (403, exchange(ui.address, star.as_bytes()).await),
        (404, ui.get(&inside, cookie).await),
        (405, ui.send("DELETE", "/login", &own, "").await),
        (405, ui.send("POST", "/assets/app.css", &own, "").await),
        (409, ui.post_form(&session, "").await),
        (413, ui.send("POST", "/login", &own, &large).await),
        (413, ui.send("GET", "/", &own, &large).await),
        (413, exchange(ui.address, chunked.as_bytes()).await),
    ];

    for (at, (status, reply)) in replies.into_iter().enumerate() {
        assert_eq!(reply.status, status, "reply {at}");
        for (name, value) in HEADERS {
            let found: Vec<&str> = reply
                .headers
                .iter()
                .filter(|(found, _)| found == name)
                .map(|(_, value)| value.as_str())
                .collect();
            assert_eq!(found, [value], "{name} of reply {at}");
        }
    }
}

#[tokio::test]
async fn the_stylesheet_needs_no_session() {
    let ui = Ui::open().await;

    let reply = ui.get("/assets/app.css", None).await;

    assert_eq!(reply.status, 200);
    let kind = reply.header("content-type").unwrap();
    assert!(kind.starts_with("text/css"), "{kind}");
    assert!(reply.body.contains("prefers-color-scheme"));
}

#[tokio::test]
async fn the_icon_needs_no_session_and_every_page_names_it() {
    let ui = Ui::open().await;
    let session = ui.sign_in().await;

    let icon = ui.get("/assets/icon.svg", None).await;

    assert_eq!(icon.status, 200);
    assert_eq!(icon.header("content-type"), Some("image/svg+xml"));
    assert!(icon.body.starts_with("<svg "), "{}", icon.body);
    for (name, value) in HEADERS {
        assert_eq!(icon.header(name), Some(value), "{name}");
    }
    let link = "<link rel=\"icon\" type=\"image/svg+xml\" href=\"/assets/icon.svg\">";
    let inside = ui.get(&session.path, Some(&session.cookie)).await;
    let outside = ui.get("/", None).await;
    for page in [inside, outside] {
        assert!(page.body.contains(link), "{}", page.body);
    }
}
