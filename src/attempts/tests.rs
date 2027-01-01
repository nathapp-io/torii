use super::*;

#[test]
fn a_time_is_kept_to_within_a_tenth() {
    for millis in [2, 7, 90, 999, 1000, 1001, 45_000, 3_600_000] {
        let took = Duration::from_millis(millis);
        let kept = Step::of(took).time().unwrap().as_secs_f64();
        let off = (kept / took.as_secs_f64() - 1.0).abs();
        assert!(off < 0.1, "{millis}: {off}");
    }
}

#[test]
fn no_time_and_any_time_have_a_step() {
    assert_eq!(Step::NONE.time(), None);
    for took in [Duration::ZERO, Duration::from_nanos(1), Duration::MAX] {
        assert!(Step::of(took).time().is_some(), "{took:?}");
    }
}

#[test]
fn a_longer_time_never_has_a_lower_step() {
    let steps: Vec<_> = (0..20_000)
        .map(|millis| Step::of(Duration::from_millis(millis)))
        .collect();
    assert!(steps.is_sorted());
}

#[test]
fn every_name_is_read_back() {
    for came in Came::ALL {
        assert_eq!(Came::named(came.name()), Some(came));
    }
}
