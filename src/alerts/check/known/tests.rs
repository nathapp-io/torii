use std::os::unix::fs::PermissionsExt;

use super::*;

const NOW: u64 = 1_800_000_000;
const DAY: u64 = 86_400;

/// What is told over checks at these times, in which it is there or not.
fn told(checks: u32, looks: &[(u64, bool)]) -> Vec<Option<News>> {
    let mut trouble = Trouble::default();
    let step = |(now, there): &(u64, bool)| {
        let (after, news) = trouble.step(*there, checks, *now);
        trouble = after;
        news
    };
    looks.iter().map(step).collect()
}

#[test]
fn trouble_is_told_once_then_daily_and_when_it_is_over() {
    use News::{Over, There};
    let looks = [
        (NOW, false),
        (NOW + 300, true),
        (NOW + 600, true),
        (NOW + 299 + DAY, true),
        (NOW + 300 + DAY, true),
        (NOW + 600 + DAY, true),
        (NOW + 900 + DAY, false),
        (NOW + 1200 + DAY, false),
    ];

    let got = told(1, &looks);

    let expected = [
        None,
        Some(There),
        None,
        None,
        Some(There),
        None,
        Some(Over),
        None,
    ];
    assert_eq!(got, expected);
}

#[test]
fn what_has_to_last_is_told_at_the_second_check_in_a_row() {
    let looks = [
        (NOW, true),
        (NOW, false),
        (NOW, true),
        (NOW, true),
        (NOW, true),
    ];

    assert_eq!(told(2, &looks), [None, None, None, Some(News::There), None]);
}

#[test]
fn a_clock_that_is_set_back_silences_nothing() {
    let looks = [(NOW + 9 * DAY, true), (NOW, true), (NOW + 300, true)];

    let got = told(1, &looks);

    assert_eq!(got, [Some(News::There), Some(News::There), None]);
}

#[test]
fn it_is_kept_for_the_user_alone_and_for_one_check_at_a_time() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("kept");
    let known = Known {
        target: Some(Target {
            command: vec!["/opt/tell".to_string(), "x".repeat(99)],
            listen: "127.0.0.1:8060".parse().unwrap(),
        }),
        down: Trouble::default().step(true, 1, NOW).0,
        backup: Trouble::default(),
    };

    let mut kept = Kept::open(&path).unwrap();
    assert_eq!(kept.known(), Known::default());
    kept.keep(&known).unwrap();
    let second = Kept::open(&path).err().unwrap();
    assert_eq!(second.kind(), ErrorKind::WouldBlock);
    drop(kept);

    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let mut kept = Kept::open(&path).unwrap();
    assert_eq!(kept.known(), known);
    // Back to what was there at first, in the same check.
    kept.keep(&Known::default()).unwrap();
    kept.keep(&known).unwrap();
    drop(kept);
    let mut kept = Kept::open(&path).unwrap();
    assert_eq!(kept.known(), known);
    // Shorter than what was there.
    kept.keep(&Known::default()).unwrap();
    drop(kept);
    assert_eq!(Kept::open(&path).unwrap().known, Some(Known::default()));
}

#[test]
fn a_damaged_file_is_as_an_empty_one() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("kept");
    for text in ["", "{\"down\":", "[]", "{\"down\":{\"checks\":-1}}"] {
        std::fs::write(&path, text).unwrap();

        let mut kept = Kept::open(&path).unwrap();

        assert_eq!(kept.known(), Known::default(), "{text}");
        kept.keep(&Known::default()).unwrap();
        drop(kept);
        assert!(Kept::open(&path).unwrap().known.is_some(), "{text}");
    }
}
