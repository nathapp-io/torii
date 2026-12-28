use super::*;

fn proxies(entries: &[&str]) -> Option<TrustedProxies> {
    let entries: Vec<String> = entries.iter().map(|entry| entry.to_string()).collect();
    TrustedProxies::parse(&entries)
}

fn address(text: &str) -> IpAddr {
    text.parse().unwrap()
}

#[test]
fn without_entries_no_address_is_trusted() {
    for trusted in [TrustedProxies::default(), proxies(&[]).unwrap()] {
        for text in ["127.0.0.1", "192.0.2.10", "::1", "::ffff:192.0.2.10"] {
            assert!(!trusted.contains(address(text)), "{text}");
        }
    }
}

#[test]
fn an_address_on_its_own_trusts_only_itself() {
    let trusted = proxies(&["192.0.2.10"]).unwrap();

    assert!(trusted.contains(address("192.0.2.10")));
    assert!(!trusted.contains(address("192.0.2.11")));
}

#[test]
fn a_network_of_all_its_bits_is_one_address() {
    let v4 = proxies(&["192.0.2.10/32"]).unwrap();
    let v6 = proxies(&["2001:db8::1/128"]).unwrap();

    assert!(v4.contains(address("192.0.2.10")) && !v4.contains(address("192.0.2.11")));
    assert!(v6.contains(address("2001:db8::1")) && !v6.contains(address("2001:db8::2")));
}

#[test]
fn a_network_of_one_family_holds_no_address_of_the_other() {
    let v4 = proxies(&["0.0.0.0/0"]).unwrap();
    let v6 = proxies(&["::/0"]).unwrap();

    assert!(v4.contains(address("192.0.2.10")) && !v4.contains(address("2001:db8::1")));
    assert!(v6.contains(address("2001:db8::1")) && !v6.contains(address("192.0.2.10")));
}

#[test]
fn a_mapped_network_is_the_ipv4_network() {
    let trusted = proxies(&["::ffff:198.51.100.0/120"]).unwrap();

    assert!(trusted.contains(address("198.51.100.7")));
    assert!(!trusted.contains(address("198.51.101.7")));
}

#[test]
fn a_list_trusts_what_any_of_its_networks_holds() {
    let trusted = proxies(&["192.0.2.10", "198.51.100.0/24", "2001:db8::/32"]).unwrap();

    for text in ["192.0.2.10", "198.51.100.7", "2001:db8::1"] {
        assert!(trusted.contains(address(text)), "{text}");
    }
    for text in ["192.0.2.11", "198.51.101.7", "2001:db9::1"] {
        assert!(!trusted.contains(address(text)), "{text}");
    }
}

#[test]
fn what_is_not_an_address_or_a_network_is_refused() {
    for entry in [
        "",
        "proxy.example.test",
        "192.0.2.10/33",
        "2001:db8::/129",
        "198.51.100.7/24",
        "::ffff:198.51.100.7/120",
        "192.0.2.10/",
        "/24",
        "192.0.2.10/-1",
        "192.0.2.0/24/8",
        " 192.0.2.10",
    ] {
        assert!(proxies(&[entry]).is_none(), "{entry}");
    }
}

#[test]
fn one_bad_entry_refuses_the_whole_list() {
    assert!(proxies(&["192.0.2.10", "zz-bad.test"]).is_none());
}
