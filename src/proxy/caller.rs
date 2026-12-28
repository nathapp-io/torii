//! Finds the caller address only when the connected peer is trusted.

use std::net::{IpAddr, SocketAddr};

use axum::http::HeaderMap;

use crate::config::TrustedProxies;

/// The caller's address, read from `X-Forwarded-For` from the right when the
/// peer is trusted, and used only to key refusal slowdown.
pub(super) fn address(peer: SocketAddr, headers: &HeaderMap, trusted: &TrustedProxies) -> IpAddr {
    if !trusted.contains(peer.ip()) {
        return peer.ip();
    }
    // Only the entry reached is read: an entry the search never gets to, to the
    // left of a caller already found, cannot change the answer.
    let mut leftmost: Option<IpAddr> = None;
    for value in headers.get_all("x-forwarded-for").iter().rev() {
        for entry in value.as_bytes().rsplit(|byte| *byte == b',') {
            let Some(address) = parse(entry) else {
                return peer.ip();
            };
            if !trusted.contains(address) {
                return address;
            }
            leftmost = Some(address);
        }
    }
    leftmost.unwrap_or(peer.ip())
}

/// The address an entry names, if it is a bare IP address with at most the
/// spaces and tabs HTTP allows around it. Anything else, bytes that are not
/// text included, is not one.
fn parse(entry: &[u8]) -> Option<IpAddr> {
    let entry = std::str::from_utf8(entry).ok()?;
    entry.trim_matches([' ', '\t']).parse().ok()
}

#[cfg(test)]
mod tests;
