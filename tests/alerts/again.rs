//! What comes of an alert whose command fails.

use std::sync::Arc;

use torii::clock::Clock;
use torii::config::Config;
use torii::store::KeyChange;

use super::told::Told;
use super::{DAY, HOUR};

/// Fails while there is a file `<file>.down`, and notes each try.
const BREAKS: &str = "t=$(cat); echo x >> \"$0.tries\"; [ ! -e \"$0.down\" ] || exit 1; \
                      echo \"$t\" >> \"$0\"";

async fn breaking() -> Told {
    let told = Told::by(BREAKS, "").await;
    told.gateway.account("prov", "main", "secret").await;
    set_down(&told, true);
    told
}

fn set_down(told: &Told, down: bool) {
    let file = told.file.with_extension("down");
    match down {
        true => std::fs::write(file, "").unwrap(),
        false => std::fs::remove_file(file).unwrap(),
    }
}

fn tries(told: &Told) -> usize {
    let tries = std::fs::read_to_string(told.file.with_extension("tries"));
    tries.unwrap_or_default().lines().count()
}

/// A key that is told of at the next look, as it ends soon.
async fn ending_key(told: &Told, label: &str) {
    let key = told.key("default", label, &[]).await;
    let change = KeyChange {
        expires: Some(Some(told.gateway.clock.now() + DAY)),
        ..KeyChange::default()
    };
    told.gateway.store.edit_key(key, change).await.unwrap();
}

#[tokio::test]
async fn an_alert_is_tried_ever_less_often_until_it_is_told() {
    let mut told = breaking().await;
    told.rest(1, 10 * HOUR);
    assert!(told.texts().await.is_empty());

    // It is to be told after two minutes: then, and 1, 3, 7, 15, 30, 45 and 60
    // minutes later.
    let mut at = Vec::new();
    for minute in 0..=62 {
        let before = tries(&told);
        assert!(told.over(1).await.is_empty());
        if tries(&told) > before {
            at.push(minute - 1);
        }
    }
    assert_eq!(at, [0, 1, 3, 7, 15, 30, 45, 60]);
    set_down(&told, false);

    let said = told.over(15).await;
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].starts_with("Provider prov has no working account"));
    assert!(told.over(30).await.is_empty(), "it is told once");
}

#[tokio::test]
async fn a_problem_that_ends_untold_is_not_told_and_neither_is_its_end() {
    let mut told = breaking().await;
    told.rest(1, 10 * HOUR);
    told.over(5).await;
    told.serve(1);
    told.over(1).await;
    set_down(&told, false);

    assert!(told.over(30).await.is_empty());
}

#[tokio::test]
async fn that_a_told_problem_is_over_is_tried_again_too() {
    let mut told = breaking().await;
    set_down(&told, false);
    told.rest(1, 10 * HOUR);
    assert_eq!(told.over(3).await.len(), 1);
    set_down(&told, true);
    told.serve(1);
    assert!(told.over(2).await.is_empty());
    set_down(&told, false);

    assert_eq!(told.over(15).await, ["Provider prov works again."]);
}

#[tokio::test]
async fn one_that_always_fails_does_not_hold_up_the_others() {
    let line = "t=$(cat); case $t in *bad*) exit 1;; esac; echo \"$t\" >> \"$0\"";
    let mut told = Told::by(line, "").await;
    for label in ["bad", "one", "two"] {
        ending_key(&told, label).await;
    }
    assert_eq!(told.over(3).await.len(), 2);
    told.over(40).await;

    // Long after the last try, and long before the next.
    ending_key(&told, "three").await;
    assert_eq!(told.over(1).await.len(), 1);
}

/// Only what was told counts toward the twenty in an hour.
#[tokio::test]
async fn failures_leave_the_hour_to_the_alerts_that_come() {
    let mut told = breaking().await;
    told.rest(1, 10 * HOUR);
    told.over(40).await;
    set_down(&told, false);
    for n in 0..19 {
        ending_key(&told, &format!("k{n}")).await;
    }

    let said = told.over(1).await;

    assert_eq!(said.len(), 20, "{said:?}");
    assert!(told.over(60).await.is_empty(), "none was held back");
}

/// As after a reload that put it right.
#[tokio::test]
async fn another_command_is_tried_at_once() {
    let mut told = breaking().await;
    told.rest(1, 10 * HOUR);
    assert!(told.over(40).await.is_empty());
    let file = told.file.to_str().unwrap();
    let command = ["/bin/sh", "-c", "cat >> \"$0\"; echo >> \"$0\"", file];
    let toml = format!(
        "[alerts]\ncommand = {}\n[providers.prov]\nbase_url = \"http://127.0.0.1:1\"\n",
        serde_json::to_string(&command).unwrap()
    );
    told.gateway.state.config = Arc::new(Config::parse(&toml).unwrap());

    assert_eq!(told.over(1).await.len(), 1);
}

/// The last thing that was told would else be that it does not work.
#[tokio::test]
async fn the_end_of_a_told_problem_is_told_also_when_it_came_back_untold() {
    let mut told = breaking().await;
    set_down(&told, false);
    told.rest(1, 10 * HOUR);
    assert_eq!(told.over(3).await.len(), 1);
    set_down(&told, true);
    for lasts in [1, 5] {
        told.serve(1);
        told.over(2).await;
        told.rest(1, 10 * HOUR);
        told.over(lasts).await;
    }

    // It is as it was told, so there is nothing to say.
    set_down(&told, false);
    assert!(told.over(20).await.is_empty());
    told.serve(1);
    assert_eq!(told.over(2).await, ["Provider prov works again."]);
}

#[tokio::test]
async fn a_limit_that_no_longer_holds_is_not_told() {
    let mut told = breaking().await;
    let key = told.key("default", "voice", &["month:requests=10"]).await;
    told.use_key(key, 10).await;
    // A look at limits that was slow puts the next one off.
    told.over(61).await;
    assert!(tries(&told) > 1);
    let rule = |text| [torii::limits::parse_rule(text).unwrap()];
    let store = told.gateway.store.clone();
    let more = rule("month:requests=1000");
    store.set_key_limits(key, &more).await.unwrap();
    told.over(61).await;
    set_down(&told, false);
    assert!(told.over(61).await.is_empty());

    // It was never told, so it is news when it holds again.
    let as_before = rule("month:requests=10");
    store.set_key_limits(key, &as_before).await.unwrap();
    assert_eq!(told.over(61).await.len(), 1);
}

#[tokio::test]
async fn one_that_always_fails_takes_no_place_of_the_twenty() {
    let line = "t=$(cat); case $t in *bad*) exit 1;; esac; echo \"$t\" >> \"$0\"";
    let mut told = Told::by(line, "").await;
    ending_key(&told, "bad").await;
    for n in 0..19 {
        ending_key(&told, &format!("k{n}")).await;
    }
    assert_eq!(told.over(3).await.len(), 19);

    ending_key(&told, "last").await;
    assert_eq!(told.over(1).await.len(), 1);
    // One too many, which is said once there is room, though the other fails.
    ending_key(&told, "more").await;
    assert!(told.over(1).await.is_empty());
    let later = told.over(90).await;
    assert_eq!(later.len(), 1, "{later:?}");
    assert!(later[0].contains("more alerts were held back"), "{later:?}");
}

#[tokio::test]
async fn many_that_wait_are_held_back_only_when_twenty_were_told() {
    let mut told = breaking().await;
    for n in 0..25 {
        ending_key(&told, &format!("k{n}")).await;
    }
    told.over(40).await;
    set_down(&told, false);

    assert_eq!(told.over(15).await.len(), 20);
    let later = told.over(75).await;
    let text = "5 more alerts were held back, as there were too many in an hour.";
    assert_eq!(later, [text]);
}

/// The wait is for the alerts that failed, not for those that come after them.
#[tokio::test]
async fn a_new_trouble_is_tried_again_soon_after_an_old_one_ended() {
    let mut told = breaking().await;
    told.rest(1, 10 * HOUR);
    told.over(40).await;
    told.serve(1);
    told.over(2).await;

    ending_key(&told, "trial").await;
    told.over(1).await;
    set_down(&told, false);

    assert_eq!(told.over(1).await.len(), 1);
}
