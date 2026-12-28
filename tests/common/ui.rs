//! A gateway with its UI open, and requests to it written by hand, so that a
//! test says every header.

use std::net::SocketAddr;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use torii::admin::client::Client;
use torii::ui::UiState;

use super::TestGateway;

pub const UI_ON: &str = "[ui]\nenabled = true\nlisten = \"127.0.0.1:0\"\n";

#[derive(Debug)]
pub struct Reply {
    pub status: u16,
    /// Names in lower case, in the order they came.
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl Reply {
    pub fn parse(text: &str) -> Reply {
        let (head, body) = text.split_once("\r\n\r\n").expect("no head");
        let mut lines = head.lines();
        let status = lines.next().unwrap().split(' ').nth(1).unwrap();
        let headers = lines.map(|line| {
            let (name, value) = line.split_once(':').unwrap();
            (name.to_ascii_lowercase(), value.trim().to_string())
        });
        Reply {
            status: status.parse().unwrap(),
            headers: headers.collect(),
            body: body.to_string(),
        }
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        let found = self.headers.iter().find(|(found, _)| found == name);
        found.map(|(_, value)| value.as_str())
    }

    /// Everything that may not differ between two replies said to be the same.
    pub fn without_date(&self) -> (u16, Vec<(String, String)>, &str) {
        let headers = self.headers.iter().filter(|(name, _)| name != "date");
        (self.status, headers.cloned().collect(), &self.body)
    }
}

/// A signed-in browser: the path of its pages and its cookie.
pub struct Signed {
    /// `/s/<path>/`
    pub path: String,
    /// `torii=<secret>`
    pub cookie: String,
}

pub struct Ui {
    pub gateway: TestGateway,
    pub address: SocketAddr,
}

/// The whole reply to `request`, sent on a connection of its own.
pub async fn exchange(address: SocketAddr, request: &[u8]) -> Reply {
    let mut stream = TcpStream::connect(address).await.unwrap();
    stream.write_all(request).await.unwrap();
    let mut reply = Vec::new();
    // A body too large is answered before it is all taken, which can reset.
    let _ = stream.read_to_end(&mut reply).await;
    Reply::parse(&String::from_utf8(reply).unwrap())
}

pub fn request(method: &str, target: &str, headers: &[(&str, &str)], body: &str) -> String {
    let mut request = format!("{method} {target} HTTP/1.1\r\n");
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    if !body.is_empty() {
        request.push_str(&format!("content-length: {}\r\n", body.len()));
    }
    request.push_str(&format!("connection: close\r\n\r\n{body}"));
    request
}

pub fn open_address(gateway: &TestGateway) -> SocketAddr {
    match gateway.gateway.ui().state() {
        UiState::Open { address } => address,
        other => panic!("the UI is not open: {other:?}"),
    }
}

/// Puts `config` in use.
pub async fn reload(gateway: &TestGateway, config: &str) {
    std::fs::write(gateway.home.path().join("config.toml"), config).unwrap();
    gateway.gateway.reload().await.unwrap();
}

#[derive(serde::Deserialize)]
struct Code {
    address: SocketAddr,
    code: String,
}

impl Ui {
    pub async fn open() -> Ui {
        Ui::over("").await
    }

    /// `open` with the providers of `providers_toml`.
    pub async fn over(providers_toml: &str) -> Ui {
        let gateway = TestGateway::start(providers_toml).await;
        reload(&gateway, &format!("{UI_ON}{providers_toml}")).await;
        let address = open_address(&gateway);
        Ui { gateway, address }
    }

    pub fn host(&self) -> String {
        self.address.to_string()
    }

    pub fn origin(&self) -> String {
        format!("http://{}", self.address)
    }

    /// As `torii ui` gets one.
    pub async fn code(&self) -> String {
        let socket = self.gateway.home.path().join("admin.sock");
        let operator = Client::connect_to(&socket).unwrap();
        let Ok(made) = operator.post::<Code>("/ui/code").await else {
            panic!("no code was made");
        };
        assert_eq!(made.address, open_address(&self.gateway));
        made.code
    }

    pub async fn send(
        &self,
        method: &str,
        target: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> Reply {
        let request = request(method, target, headers, body);
        exchange(self.address, request.as_bytes()).await
    }

    pub async fn get(&self, target: &str, cookie: Option<&str>) -> Reply {
        let host = self.host();
        let mut headers = vec![("host", host.as_str())];
        headers.extend(cookie.map(|cookie| ("cookie", cookie)));
        self.send("GET", target, &headers, "").await
    }

    /// A form sent as the browser sends it from a page of this port.
    pub async fn post(&self, target: &str, cookie: Option<&str>, body: &str) -> Reply {
        let (host, origin) = (self.host(), self.origin());
        let mut headers = vec![
            ("host", host.as_str()),
            ("origin", origin.as_str()),
            ("content-type", "application/x-www-form-urlencoded"),
        ];
        headers.extend(cookie.map(|cookie| ("cookie", cookie)));
        self.send("POST", target, &headers, body).await
    }

    pub async fn login(&self, code: &str) -> Reply {
        self.post("/login", None, &format!("code={code}")).await
    }

    /// What the reply to a good sign-in leaves a browser with.
    pub fn session(&self, reply: Reply) -> Signed {
        assert_eq!(reply.status, 303, "{}", reply.body);
        let cookie = reply.header("set-cookie").unwrap();
        Signed {
            path: reply.header("location").unwrap().to_string(),
            cookie: cookie.split(';').next().unwrap().to_string(),
        }
    }

    pub async fn sign_in(&self) -> Signed {
        let code = self.code().await;
        self.session(self.login(&code).await)
    }

    /// The token of the form on the signed-in page.
    pub async fn token(&self, session: &Signed) -> String {
        let page = self.get(&session.path, Some(&session.cookie)).await;
        let (_, rest) = page.body.split_once("name=\"token\" value=\"").unwrap();
        rest.split('"').next().unwrap().to_string()
    }

    /// Posts `body` to the sign-out form.
    pub async fn post_form(&self, session: &Signed, body: &str) -> Reply {
        let target = format!("{}sign-out", session.path);
        self.post(&target, Some(&session.cookie), body).await
    }

    pub async fn sign_out(&self, session: &Signed) -> Reply {
        let token = self.token(session).await;
        self.post_form(session, &format!("token={token}")).await
    }
}
