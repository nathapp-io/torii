use std::net::{IpAddr, SocketAddr};

use axum::http::{HeaderMap, HeaderValue};

use super::address;
use crate::config::TrustedProxies;

fn trusted(entries: &[&str]) -> TrustedProxies {
    TrustedProxies::parse(
        &entries
            .iter()
            .map(|entry| entry.to_string())
            .collect::<Vec<_>>(),
    )
    .unwrap()
}

fn caller(peer: &str, headers: &[&str], proxies: &[&str]) -> IpAddr {
    let headers: Vec<&[u8]> = headers.iter().map(|value| value.as_bytes()).collect();
    caller_bytes(peer, &headers, proxies)
}

/// `caller` for values that need not be text.
fn caller_bytes(peer: &str, headers: &[&[u8]], proxies: &[&str]) -> IpAddr {
    let mut map = HeaderMap::new();
    for value in headers {
        map.append("x-forwarded-for", HeaderValue::from_bytes(value).unwrap());
    }
    address(peer.parse::<SocketAddr>().unwrap(), &map, &trusted(proxies))
}

#[test]
fn resolves_forwarded_chain_from_right_skipping_trusted_proxies() {
    assert_eq!(
        caller(
            "198.51.100.2:80",
            &["203.0.113.9, 192.0.2.1, 198.51.100.7"],
            &["198.51.100.0/24"]
        ),
        "192.0.2.1".parse::<IpAddr>().unwrap()
    );
}

#[test]
fn joins_multiple_forwarded_headers_in_received_order() {
    assert_eq!(
        caller(
            "198.51.100.2:80",
            &["203.0.113.9", "192.0.2.1"],
            &["198.51.100.0/24"]
        ),
        "192.0.2.1".parse::<IpAddr>().unwrap()
    );
}

#[test]
fn malformed_forwarded_entry_falls_back_to_peer() {
    assert_eq!(
        caller(
            "198.51.100.2:80",
            &["192.0.2.1, unknown"],
            &["198.51.100.0/24"]
        ),
        "198.51.100.2".parse::<IpAddr>().unwrap()
    );
}

/// Entries that are not text, to the left of a caller the search has already
/// found, are never read and do not hide it.
#[test]
fn bytes_that_are_not_text_to_the_left_leave_the_caller() {
    assert_eq!(
        caller_bytes(
            "198.51.100.2:80",
            &[b"\xff203.0.113.9, 192.0.2.1"],
            &["198.51.100.0/24"]
        ),
        "192.0.2.1".parse::<IpAddr>().unwrap()
    );
    assert_eq!(
        caller_bytes(
            "198.51.100.2:80",
            &[b"\xff", b"192.0.2.1"],
            &["198.51.100.0/24"]
        ),
        "192.0.2.1".parse::<IpAddr>().unwrap()
    );
}

/// An entry that is not text, reached before any caller was found, ends the
/// search with the peer's address.
#[test]
fn bytes_that_are_not_text_to_the_right_use_the_peer() {
    assert_eq!(
        caller_bytes(
            "198.51.100.2:80",
            &[b"192.0.2.1, \xff"],
            &["198.51.100.0/24"]
        ),
        "198.51.100.2".parse::<IpAddr>().unwrap()
    );
}

/// Only the spaces and tabs HTTP allows around an entry are taken off.
#[test]
fn only_a_space_or_a_tab_may_surround_an_entry() {
    let caller =
        |value: &str| caller_bytes("198.51.100.2:80", &[value.as_bytes()], &["198.51.100.0/24"]);
    let found = "192.0.2.1".parse::<IpAddr>().unwrap();
    let peer = "198.51.100.2".parse::<IpAddr>().unwrap();

    assert_eq!(caller(" \t192.0.2.1\t "), found);
    assert_eq!(caller("\u{a0}192.0.2.1"), peer);
    assert_eq!(caller("192.0.2.1\u{2003}"), peer);
}

#[test]
fn all_trusted_entries_select_leftmost_and_missing_uses_peer() {
    assert_eq!(
        caller(
            "198.51.100.2:80",
            &["198.51.100.8, 198.51.100.7"],
            &["198.51.100.0/24"]
        ),
        "198.51.100.8".parse::<IpAddr>().unwrap()
    );
    assert_eq!(
        caller("198.51.100.2:80", &[], &["198.51.100.0/24"]),
        "198.51.100.2".parse::<IpAddr>().unwrap()
    );
}
