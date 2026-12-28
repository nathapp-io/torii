//! The proxies whose `X-Forwarded-For` is believed: addresses and networks.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use super::ConfigError;

/// How many bits of an IPv6 address hold the IPv4 address it maps.
const MAPPED_BITS: u8 = 96;

/// Addresses and networks whose `X-Forwarded-For` is believed. Empty: none of
/// them, so the address a caller claims is never used.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrustedProxies {
    networks: Vec<Network>,
}

/// The setting as the file spells it, in use. No error repeats an entry.
pub(crate) fn read(entries: Option<Vec<String>>) -> Result<TrustedProxies, ConfigError> {
    let entries = entries.unwrap_or_default();
    TrustedProxies::parse(&entries).ok_or(ConfigError::TrustedProxies)
}

impl TrustedProxies {
    /// Reads each entry as an address, or as a network written
    /// `<address>/<prefix bits>`. `None` when an entry is neither, when a
    /// prefix length is too long for its family, or when a network has host
    /// bits set, such as `198.51.100.7/24`.
    pub(crate) fn parse(entries: &[String]) -> Option<TrustedProxies> {
        let networks: Option<Vec<Network>> = entries.iter().map(|e| Network::parse(e)).collect();
        Some(TrustedProxies {
            networks: networks?,
        })
    }

    /// Whether `address` is one of the proxies. An IPv4 address written as an
    /// IPv4-mapped IPv6 address is the same address as the IPv4 one.
    pub fn contains(&self, address: IpAddr) -> bool {
        let address = unmapped(address);
        self.networks.iter().any(|net| net.contains(address))
    }
}

/// One trusted address, with a prefix length that narrows it to a network.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Network {
    /// With the host bits clear.
    address: IpAddr,
    bits: u8,
}

impl Network {
    fn parse(entry: &str) -> Option<Network> {
        let (address, bits) = match entry.split_once('/') {
            Some((address, bits)) => (address, Some(bits)),
            None => (entry, None),
        };
        let address: IpAddr = address.parse().ok()?;
        let bits = match bits {
            Some(bits) => bits.parse().ok()?,
            // An address on its own trusts only itself.
            None => max_bits(address),
        };
        if bits > max_bits(address) {
            return None;
        }
        // As in `contains`, so that both sides of a comparison are written
        // the same way.
        let (address, bits) = unmapped_network(address, bits);
        is_network(address, bits).then_some(Network { address, bits })
    }

    fn contains(&self, address: IpAddr) -> bool {
        match (self.address, address) {
            (IpAddr::V4(net), IpAddr::V4(address)) => network_v4(address, self.bits) == net,
            (IpAddr::V6(net), IpAddr::V6(address)) => network_v6(address, self.bits) == net,
            // A network of one family holds no address of the other; the
            // IPv4-mapped spelling was taken off before this.
            _ => false,
        }
    }
}

fn max_bits(address: IpAddr) -> u8 {
    match address {
        IpAddr::V4(_) => 32,
        IpAddr::V6(_) => 128,
    }
}

/// An IPv4-mapped IPv6 address is the IPv4 address it maps.
fn unmapped(address: IpAddr) -> IpAddr {
    let IpAddr::V6(v6) = address else {
        return address;
    };
    match v6.to_ipv4_mapped() {
        Some(v4) => IpAddr::V4(v4),
        None => address,
    }
}

/// The same, for a network: the 96 bits of the mapping no longer count.
fn unmapped_network(address: IpAddr, bits: u8) -> (IpAddr, u8) {
    let IpAddr::V6(v6) = address else {
        return (address, bits);
    };
    match v6.to_ipv4_mapped() {
        Some(v4) if bits >= MAPPED_BITS => (IpAddr::V4(v4), bits - MAPPED_BITS),
        _ => (address, bits),
    }
}

/// Whether the bits below `bits` are clear, as a network's are.
fn is_network(address: IpAddr, bits: u8) -> bool {
    match address {
        IpAddr::V4(v4) => network_v4(v4, bits) == v4,
        IpAddr::V6(v6) => network_v6(v6, bits) == v6,
    }
}

/// The bits of `address` that a network of `bits` keeps.
fn network_v4(address: Ipv4Addr, bits: u8) -> Ipv4Addr {
    let kept = match bits {
        0 => 0,
        bits => u32::MAX << (32 - u32::from(bits)),
    };
    Ipv4Addr::from(address.to_bits() & kept)
}

fn network_v6(address: Ipv6Addr, bits: u8) -> Ipv6Addr {
    let kept = match bits {
        0 => 0,
        bits => u128::MAX << (128 - u32::from(bits)),
    };
    Ipv6Addr::from(address.to_bits() & kept)
}

#[cfg(test)]
mod tests;
