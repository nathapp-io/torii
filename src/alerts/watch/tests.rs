use std::collections::{HashMap, HashSet};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::{Kind, News, Problem, Seen, Watch};
use crate::alerts::Alert;

const MINUTE: Duration = Duration::from_secs(60);

fn at(minutes: u32) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_800_000_000) + minutes * MINUTE
}

fn alert(text: &str) -> Alert {
    Alert::new("test", text.to_string())
}

/// A problem that is told after ten minutes, as `<id> is bad`.
fn problem(id: &str) -> Problem {
    Problem {
        id: id.to_string(),
        after: 10 * MINUTE,
        quiet: false,
        until: None,
        form: "bad",
        alert: alert(&format!("{id} is bad")),
    }
}

fn seen(problems: Vec<Problem>) -> Seen {
    Seen {
        kind: Kind::Accounts,
        problems,
        unproven: HashSet::new(),
        well: HashMap::new(),
    }
}

fn well(id: &str) -> Seen {
    Seen {
        well: HashMap::from([(id.to_string(), alert(&format!("{id} is well")))]),
        ..seen(Vec::new())
    }
}

/// What is to be told, all of which then is.
fn told(watch: &mut Watch, now: SystemTime, seen: Seen) -> Vec<String> {
    let mut texts = Vec::new();
    for news in watch.step(now, seen) {
        if let News::Tell(id, alert) = news {
            watch.was_told(&id);
            texts.push(alert.text);
        }
    }
    texts
}

/// What is to be told or no longer so, when nothing can be told.
fn untold(watch: &mut Watch, now: SystemTime, seen: Seen) -> Vec<String> {
    let news = watch.step(now, seen).into_iter();
    news.map(|news| match news {
        News::Tell(_, alert) => alert.text,
        News::Drop(id) => format!("drop {id}"),
    })
    .collect()
}

#[test]
fn a_problem_is_told_once_when_it_has_lasted() {
    let mut watch = Watch::default();
    let mut all = Vec::new();
    for minute in 0..30 {
        for text in told(&mut watch, at(minute), seen(vec![problem("a")])) {
            all.push((minute, text));
        }
    }

    assert_eq!(all, [(10, "a is bad".to_string())]);
}

#[test]
fn a_short_problem_is_not_told_and_the_next_one_starts_anew() {
    let mut watch = Watch::default();
    for minute in [0, 9] {
        assert!(told(&mut watch, at(minute), seen(vec![problem("a")])).is_empty());
    }
    assert!(told(&mut watch, at(10), well("a")).is_empty());

    for minute in [11, 20] {
        assert!(told(&mut watch, at(minute), seen(vec![problem("a")])).is_empty());
    }
    let after = told(&mut watch, at(21), seen(vec![problem("a")]));
    assert_eq!(after, ["a is bad"]);
}

#[test]
fn what_was_told_is_told_to_be_over_once() {
    let mut watch = Watch::default();
    told(&mut watch, at(0), seen(vec![problem("a")]));
    assert_eq!(told(&mut watch, at(10), seen(vec![problem("a")])).len(), 1);

    assert_eq!(told(&mut watch, at(11), well("a")), ["a is well"]);

    assert!(told(&mut watch, at(12), well("a")).is_empty());
}

/// An account whose rest ran out may fail again at its next request.
#[test]
fn what_is_not_proven_well_is_still_the_same_problem() {
    let mut watch = Watch::default();
    told(&mut watch, at(0), seen(vec![problem("a")]));
    told(&mut watch, at(10), seen(vec![problem("a")]));
    let unproven = || Seen {
        unproven: HashSet::from(["a".to_string()]),
        ..seen(Vec::new())
    };

    assert!(told(&mut watch, at(11), unproven()).is_empty());
    assert!(told(&mut watch, at(30), seen(vec![problem("a")])).is_empty());
    assert_eq!(told(&mut watch, at(31), well("a")), ["a is well"]);

    // One that was not told yet does not add up over hours.
    told(&mut watch, at(40), seen(vec![problem("a")]));
    told(&mut watch, at(41), unproven());
    assert!(told(&mut watch, at(300), seen(vec![problem("a")])).is_empty());
}

/// Deleted, or disabled by the operator.
#[test]
fn what_is_gone_is_forgotten_without_a_word() {
    let mut watch = Watch::default();
    told(&mut watch, at(0), seen(vec![problem("a")]));
    told(&mut watch, at(10), seen(vec![problem("a")]));

    assert!(told(&mut watch, at(11), seen(Vec::new())).is_empty());
    assert!(told(&mut watch, at(12), well("a")).is_empty());

    told(&mut watch, at(13), seen(vec![problem("a")]));
    assert_eq!(told(&mut watch, at(23), seen(vec![problem("a")])).len(), 1);
}

#[test]
fn what_has_an_end_is_told_once_until_then() {
    let mut watch = Watch::default();
    let full = || Problem {
        after: Duration::ZERO,
        until: Some(at(60)),
        ..problem("full")
    };
    assert_eq!(told(&mut watch, at(0), seen(vec![full()])).len(), 1);

    assert!(told(&mut watch, at(5), seen(Vec::new())).is_empty());
    assert!(told(&mut watch, at(6), seen(vec![full()])).is_empty());

    told(&mut watch, at(61), seen(Vec::new()));
    assert_eq!(told(&mut watch, at(62), seen(vec![full()])).len(), 1);
}

#[test]
fn a_quiet_one_is_told_when_it_is_no_longer_quiet() {
    let mut watch = Watch::default();
    let quiet = || Problem {
        quiet: true,
        ..problem("a")
    };
    for minute in [0, 15] {
        assert!(told(&mut watch, at(minute), seen(vec![quiet()])).is_empty());
    }

    assert_eq!(told(&mut watch, at(16), seen(vec![problem("a")])).len(), 1);
}

/// What could not be read is not over.
#[test]
fn one_kind_says_nothing_about_another() {
    let mut watch = Watch::default();
    told(&mut watch, at(0), seen(vec![problem("a")]));
    let limits = Seen {
        kind: Kind::Limits,
        ..seen(Vec::new())
    };
    assert!(told(&mut watch, at(5), limits).is_empty());

    assert_eq!(told(&mut watch, at(10), seen(vec![problem("a")])).len(), 1);
}

#[test]
fn a_clock_that_is_set_back_does_no_harm() {
    let mut watch = Watch::default();
    told(&mut watch, at(100), seen(vec![problem("a")]));

    assert!(told(&mut watch, at(50), seen(vec![problem("a")])).is_empty());
    assert_eq!(told(&mut watch, at(60), seen(vec![problem("a")])).len(), 1);
}

/// Something else is to be done about it now.
#[test]
fn a_problem_that_becomes_another_is_told_again() {
    let mut watch = Watch::default();
    told(&mut watch, at(0), seen(vec![problem("a")]));
    assert_eq!(told(&mut watch, at(10), seen(vec![problem("a")])).len(), 1);
    let worse = || Problem {
        form: "worse",
        ..problem("a")
    };

    assert_eq!(told(&mut watch, at(11), seen(vec![worse()])).len(), 1);
    assert!(told(&mut watch, at(12), seen(vec![worse()])).is_empty());
}

#[test]
fn what_is_over_before_it_was_told_is_told_no_more() {
    for over in [well("a"), seen(Vec::new())] {
        let mut watch = Watch::default();
        untold(&mut watch, at(0), seen(vec![problem("a")]));
        assert_eq!(
            untold(&mut watch, at(10), seen(vec![problem("a")])),
            ["a is bad"]
        );
        assert!(untold(&mut watch, at(11), seen(vec![problem("a")])).is_empty());

        assert_eq!(untold(&mut watch, at(12), over), ["drop a"]);
    }
}

/// The operator knows of it, though not how it stood last.
#[test]
fn what_was_told_in_an_earlier_form_is_told_to_be_over() {
    let mut watch = Watch::default();
    told(&mut watch, at(0), seen(vec![problem("a")]));
    told(&mut watch, at(10), seen(vec![problem("a")]));
    let worse = Problem {
        form: "worse",
        ..problem("a")
    };
    assert_eq!(untold(&mut watch, at(11), seen(vec![worse])), ["a is bad"]);

    assert_eq!(untold(&mut watch, at(12), well("a")), ["a is well"]);
}

#[test]
fn what_is_again_as_it_was_told_is_not_told_twice() {
    let mut watch = Watch::default();
    told(&mut watch, at(0), seen(vec![problem("a")]));
    told(&mut watch, at(10), seen(vec![problem("a")]));
    let worse = Problem {
        form: "worse",
        ..problem("a")
    };
    untold(&mut watch, at(11), seen(vec![worse]));

    let back = untold(&mut watch, at(12), seen(vec![problem("a")]));
    assert_eq!(back, ["drop a"]);
    assert!(untold(&mut watch, at(13), seen(vec![problem("a")])).is_empty());
}

/// Only their number is told, so nobody knows which they were.
#[test]
fn the_end_of_what_was_held_back_is_not_told() {
    let mut watch = Watch::default();
    untold(&mut watch, at(0), seen(vec![problem("a")]));
    assert_eq!(
        untold(&mut watch, at(10), seen(vec![problem("a")])).len(),
        1
    );
    watch.was_held_back("a");

    assert!(untold(&mut watch, at(11), seen(vec![problem("a")])).is_empty());
    assert_eq!(untold(&mut watch, at(12), well("a")), ["drop a"]);
}
