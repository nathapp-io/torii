//! Slowing an address that keeps sending bad gateway keys. The state is in
//! memory, bounded, and lost on restart.

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use tokio::time::Instant;

/// How long a slowed address waits for each further refusal.
pub const DELAY: Duration = Duration::from_secs(1);
/// This many failures inside `WINDOW` slow an address.
const THRESHOLD: usize = 5;
/// Also how long an address must stop failing to be forgotten.
const WINDOW: Duration = Duration::from_secs(60);
const MAX_ADDRESSES: usize = 4096;

struct Failures {
    /// The latest failures, at most `THRESHOLD` of them.
    recent: VecDeque<Instant>,
    last: Instant,
    slowed: bool,
}

#[derive(Default)]
pub struct Slowdown {
    addresses: Mutex<HashMap<IpAddr, Failures>>,
}

impl Slowdown {
    /// Notes a failed authentication from `address` at `now` and says whether
    /// its refusal must wait. The failure that reaches the threshold does not.
    pub fn failed(&self, address: IpAddr, now: Instant) -> bool {
        // The map holds no invariant that a panic elsewhere could break.
        let mut addresses = self
            .addresses
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if addresses.len() >= MAX_ADDRESSES && !addresses.contains_key(&address) {
            evict_oldest(&mut addresses);
        }
        let found = addresses.entry(address).or_insert_with(|| Failures {
            recent: VecDeque::new(),
            last: now,
            slowed: false,
        });
        if now.duration_since(found.last) >= WINDOW {
            found.recent.clear();
            found.slowed = false;
        }
        found.last = now;
        if found.slowed {
            return true;
        }
        found.recent.push_back(now);
        found.recent.retain(|&at| now.duration_since(at) < WINDOW);
        found.slowed = found.recent.len() >= THRESHOLD;
        false
    }
}

/// Drops the address whose latest failure is the oldest.
fn evict_oldest(addresses: &mut HashMap<IpAddr, Failures>) {
    let oldest = addresses
        .iter()
        .min_by_key(|(_, failures)| failures.last)
        .map(|(address, _)| *address);
    if let Some(oldest) = oldest {
        addresses.remove(&oldest);
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;

    fn address(n: u32) -> IpAddr {
        IpAddr::V4(Ipv4Addr::from(n))
    }

    fn after(start: Instant, seconds: u64) -> Instant {
        start + Duration::from_secs(seconds)
    }

    #[test]
    fn the_sixth_failure_inside_the_window_waits() {
        let slowdown = Slowdown::default();
        let start = Instant::now();

        let waits: Vec<bool> = (0..7)
            .map(|n| slowdown.failed(address(1), after(start, n)))
            .collect();

        assert_eq!(waits, [false, false, false, false, false, true, true]);
    }

    #[test]
    fn failures_spread_past_the_window_do_not_add_up() {
        let slowdown = Slowdown::default();
        let start = Instant::now();

        for n in 0..20 {
            assert!(!slowdown.failed(address(1), after(start, n * 16)), "{n}");
        }
    }

    #[test]
    fn a_slowed_address_stays_slowed_until_it_is_quiet_for_the_window() {
        let slowdown = Slowdown::default();
        let start = Instant::now();
        for _ in 0..5 {
            slowdown.failed(address(1), start);
        }

        assert!(slowdown.failed(address(1), after(start, 59)));
        assert!(slowdown.failed(address(1), after(start, 118)));
        assert!(!slowdown.failed(address(1), after(start, 178)));
        assert!(!slowdown.failed(address(2), start));
    }

    #[test]
    fn the_address_that_failed_longest_ago_is_forgotten_when_full() {
        let slowdown = Slowdown::default();
        let start = Instant::now();
        for _ in 0..5 {
            slowdown.failed(address(0), start);
            slowdown.failed(address(1), after(start, 1));
        }
        for n in 2..=MAX_ADDRESSES as u32 {
            slowdown.failed(address(n), after(start, 2));
        }

        assert_eq!(slowdown.addresses.lock().unwrap().len(), MAX_ADDRESSES);
        assert!(slowdown.failed(address(1), after(start, 3)));
        assert!(!slowdown.failed(address(0), after(start, 3)));
    }
}
