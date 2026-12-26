//! A request written by hand, for paths and headers an HTTP client would rewrite.

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// Sends a GET and returns the status and the whole reply as text.
pub async fn raw_request(base: &str, target: &str, headers: &[(&str, &str)]) -> (u16, String) {
    raw_send(base, "GET", target, headers).await
}

pub async fn raw_send(
    base: &str,
    method: &str,
    target: &str,
    headers: &[(&str, &str)],
) -> (u16, String) {
    let address = base.strip_prefix("http://").unwrap();
    let mut request = format!("{method} {target} HTTP/1.1\r\nhost: {address}\r\n");
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    // `close` is appended last so a caller's own `connection` header comes first.
    request.push_str("connection: close\r\n\r\n");
    let mut stream = TcpStream::connect(address).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).await.unwrap();
    let status = reply.split(' ').nth(1).unwrap().parse().unwrap();
    (status, reply)
}
