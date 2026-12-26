//! Running the built `torii` binary against a test gateway's home.

use std::path::Path;
use std::process::Output;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;

use super::common::{Canned, FakeUpstream, TestGateway};

/// Ten tokens; 10 USD at the price of `prov`.
pub const WITH_USAGE: &str = r#"{"model":"claude-x","usage":{"input_tokens":4,"output_tokens":6}}"#;

/// A gateway with a priced provider `prov` and an unpriced one, `other`.
pub async fn setup() -> (FakeUpstream, TestGateway) {
    let upstream = FakeUpstream::start().await;
    let address = upstream.addr;
    let toml = format!(
        "[providers.prov]\nbase_url = \"http://{address}\"\n\
         [providers.prov.prices]\n\
         claude-x = {{ input = 1000000.0, output = 1000000.0 }}\n\
         [providers.other]\nbase_url = \"http://{address}\"\n"
    );
    let gateway = TestGateway::start(&toml).await;
    (upstream, gateway)
}

pub struct Ran {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

/// Runs the binary with `home` as `TORII_HOME`, off the runtime's thread so the
/// gateway in this process can answer it.
pub async fn run_in(home: &Path, args: &[&str], stdin: &[u8]) -> Ran {
    let home = home.to_path_buf();
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    let stdin = stdin.to_vec();
    let output: Output = tokio::task::spawn_blocking(move || {
        assert_cmd::Command::new(env!("CARGO_BIN_EXE_torii"))
            .args(args)
            .env("TORII_HOME", home)
            .write_stdin(stdin)
            .timeout(Duration::from_secs(30))
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    Ran {
        code: output.status.code(),
        stdout: String::from_utf8(output.stdout).unwrap(),
        stderr: String::from_utf8(output.stderr).unwrap(),
    }
}

/// A command that must succeed.
pub async fn ok(gateway: &TestGateway, args: &[&str]) -> Ran {
    let ran = run_in(gateway.home.path(), args, b"").await;
    assert_eq!(ran.code, Some(0), "{args:?}: {}", ran.stderr);
    ran
}

pub async fn add_account(gateway: &TestGateway, provider: &str, name: &str, secret: &str) {
    let line = format!("{secret}\n");
    let args = ["account", "add", provider, name];
    let ran = run_in(gateway.home.path(), &args, line.as_bytes()).await;
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
}

/// The words of the table row that has `word` as one of its cells.
pub fn row(table: &str, word: &str) -> Vec<String> {
    let words = |line: &str| -> Vec<String> { line.split_whitespace().map(Into::into).collect() };
    table
        .lines()
        .map(words)
        .find(|cells| cells.iter().any(|cell| cell == word))
        .unwrap_or_else(|| panic!("no row with {word} in:\n{table}"))
}

/// Sends a proxied request and returns its status.
pub async fn proxy(gateway: &TestGateway, key: &str, provider: &str) -> u16 {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let reply = client
        .post(gateway.url(&format!("/p/{provider}/v1/messages")))
        .header("x-api-key", key)
        .body("{}")
        .send()
        .await
        .unwrap();
    let status = reply.status().as_u16();
    reply.bytes().await.unwrap();
    status
}

pub fn answer(upstream: &FakeUpstream, status: u16, body: &str) {
    upstream.enqueue(Canned::new(status, &[], vec![body.as_bytes().to_vec()]));
}

/// The account secrets the upstream was sent, in order.
pub fn secrets(upstream: &FakeUpstream) -> Vec<String> {
    upstream
        .seen()
        .iter()
        .map(|seen| seen.values("x-api-key").join(","))
        .collect()
}

/// One request written by hand to the admin socket: the status and the body.
pub async fn admin(gateway: &TestGateway, method: &str, target: &str, body: &str) -> (u16, String) {
    let path = gateway.home.path().join("admin.sock");
    let mut stream = UnixStream::connect(path).await.unwrap();
    let request = format!(
        "{method} {target} HTTP/1.1\r\nhost: torii\r\ncontent-length: {}\r\n\
         connection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).await.unwrap();
    let status = reply.split(' ').nth(1).unwrap().parse().unwrap();
    let body = reply.split_once("\r\n\r\n").unwrap().1.to_string();
    (status, body)
}
