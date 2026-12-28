use std::time::UNIX_EPOCH;

use super::*;
use crate::clock::ManualClock;

const SECOND: Duration = Duration::from_secs(1);
const MINUTE: Duration = Duration::from_secs(60);

fn sessions() -> (Arc<ManualClock>, Sessions) {
    let start = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
    let clock = Arc::new(ManualClock::new(start));
    (clock.clone(), Sessions::new(clock))
}

fn signed_in(sessions: &Sessions) -> NewSession {
    sessions.sign_in(&sessions.new_code()).unwrap()
}

fn find(sessions: &Sessions, new: &NewSession) -> Option<Session> {
    sessions.find(&new.path, &[&new.secret])
}

#[test]
fn a_code_works_once() {
    let (_, sessions) = sessions();
    let code = sessions.new_code();

    assert!(sessions.sign_in("no such code").is_none());
    assert!(sessions.sign_in(&code).is_some());
    assert!(sessions.sign_in(&code).is_none());
}

#[test]
fn a_code_is_good_for_two_minutes() {
    let (clock, sessions) = sessions();
    let early = sessions.new_code();
    let late = sessions.new_code();

    clock.advance(2 * MINUTE - SECOND);
    assert!(sessions.sign_in(&early).is_some());
    clock.advance(SECOND);
    assert!(sessions.sign_in(&late).is_none());
}

#[test]
fn what_is_handed_out_is_32_random_bytes() {
    let (_, sessions) = sessions();
    let new = signed_in(&sessions);
    let session = find(&sessions, &new).unwrap();
    let handed = [
        sessions.new_code(),
        sessions.form_token(&session),
        new.path,
        new.secret,
    ];

    for value in &handed {
        assert_eq!(URL_SAFE_NO_PAD.decode(value).unwrap().len(), 32);
    }
    let different: std::collections::BTreeSet<_> = handed.iter().collect();
    assert_eq!(different.len(), handed.len());
}

#[test]
fn a_session_ends_an_hour_after_its_last_use() {
    let (clock, sessions) = sessions();
    let new = signed_in(&sessions);

    clock.advance(60 * MINUTE - SECOND);
    assert!(find(&sessions, &new).is_some());
    clock.advance(60 * MINUTE - SECOND);
    assert!(find(&sessions, &new).is_some());
    clock.advance(60 * MINUTE);
    assert!(find(&sessions, &new).is_none());
}

#[test]
fn a_session_ends_after_twelve_hours_however_much_it_is_used() {
    let (clock, sessions) = sessions();
    let new = signed_in(&sessions);

    for _ in 0..23 {
        clock.advance(30 * MINUTE);
        assert!(find(&sessions, &new).is_some());
    }
    clock.advance(30 * MINUTE - SECOND);
    assert!(find(&sessions, &new).is_some());
    clock.advance(SECOND);
    assert!(find(&sessions, &new).is_none());
}

#[test]
fn neither_the_path_nor_the_secret_works_alone() {
    let (_, sessions) = sessions();
    let one = signed_in(&sessions);
    let other = signed_in(&sessions);

    assert!(sessions.find(&one.path, &[]).is_none());
    assert!(sessions.find("", &[&one.secret]).is_none());
    assert!(sessions.find(&one.path, &[&other.secret]).is_none());
    assert!(sessions.find(&one.path, &[&one.path]).is_none());
    assert!(sessions.find(&one.secret, &[&one.secret]).is_none());
    let among = ["other", &other.secret, &one.secret];
    assert!(sessions.find(&one.path, &among).is_some());
}

#[test]
fn signing_out_ends_that_session_only() {
    let (_, sessions) = sessions();
    let one = signed_in(&sessions);
    let other = signed_in(&sessions);

    sessions.sign_out(&find(&sessions, &one).unwrap());

    assert!(find(&sessions, &one).is_none());
    assert!(find(&sessions, &other).is_some());
}

#[test]
fn a_form_token_works_once_and_in_its_own_session() {
    let (_, sessions) = sessions();
    let one = find(&sessions, &signed_in(&sessions)).unwrap();
    let other = find(&sessions, &signed_in(&sessions)).unwrap();
    let token = sessions.form_token(&one);

    assert!(!sessions.use_token(&other, &token));
    assert!(!sessions.use_token(&one, "no such token"));
    assert!(sessions.use_token(&one, &token));
    assert!(!sessions.use_token(&one, &token));
}

#[test]
fn a_token_of_a_session_that_is_over_is_refused() {
    let (clock, sessions) = sessions();
    let session = find(&sessions, &signed_in(&sessions)).unwrap();
    let token = sessions.form_token(&session);

    clock.advance(60 * MINUTE);

    assert!(!sessions.use_token(&session, &token));
}

#[test]
fn the_oldest_code_goes_when_sixteen_wait() {
    let (_, sessions) = sessions();
    let codes: Vec<String> = (0..17).map(|_| sessions.new_code()).collect();

    assert!(sessions.sign_in(&codes[0]).is_none());
    assert!(sessions.sign_in(&codes[1]).is_some());
    assert!(sessions.sign_in(&codes[16]).is_some());
}

#[test]
fn the_oldest_session_goes_when_there_are_32() {
    let (_, sessions) = sessions();
    let made: Vec<NewSession> = (0..33).map(|_| signed_in(&sessions)).collect();

    assert!(find(&sessions, &made[0]).is_none());
    assert!(find(&sessions, &made[1]).is_some());
    assert!(find(&sessions, &made[32]).is_some());
}

#[test]
fn the_oldest_token_goes_when_256_wait() {
    let (_, sessions) = sessions();
    let session = find(&sessions, &signed_in(&sessions)).unwrap();
    let tokens: Vec<String> = (0..257).map(|_| sessions.form_token(&session)).collect();

    assert!(!sessions.use_token(&session, &tokens[0]));
    assert!(sessions.use_token(&session, &tokens[1]));
    assert!(sessions.use_token(&session, &tokens[256]));
}

#[test]
fn nothing_works_once_the_port_has_ended_them() {
    let (_, sessions) = sessions();
    let new = signed_in(&sessions);
    let session = find(&sessions, &new).unwrap();
    let token = sessions.form_token(&session);
    let code = sessions.new_code();

    sessions.end();

    assert!(find(&sessions, &new).is_none());
    assert!(!sessions.use_token(&session, &token));
    assert!(sessions.sign_in(&code).is_none());
    // Not even what is made afterwards.
    assert!(sessions.sign_in(&sessions.new_code()).is_none());
}

/// A clock that can be set back.
struct SetClock(std::sync::Mutex<SystemTime>);

impl SetClock {
    fn set(&self, time: SystemTime) {
        *self.0.lock().unwrap() = time;
    }
}

impl Clock for SetClock {
    fn now(&self) -> SystemTime {
        *self.0.lock().unwrap()
    }
}

#[test]
fn a_clock_set_back_up_to_a_minute_ends_nothing() {
    let start = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
    let clock = Arc::new(SetClock(std::sync::Mutex::new(start)));
    let sessions = Sessions::new(clock.clone());
    let new = signed_in(&sessions);
    let code = sessions.new_code();

    clock.set(start - MINUTE);

    assert!(find(&sessions, &new).is_some());
    assert!(sessions.sign_in(&code).is_some());
}

#[test]
fn a_clock_set_back_further_ends_codes_and_sessions() {
    let start = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
    let clock = Arc::new(SetClock(std::sync::Mutex::new(start)));
    let sessions = Sessions::new(clock.clone());
    let new = signed_in(&sessions);
    let code = sessions.new_code();

    clock.set(start - MINUTE - SECOND);

    assert!(find(&sessions, &new).is_none());
    assert!(sessions.sign_in(&code).is_none());
}

#[test]
fn a_notice_is_shown_once_and_only_a_handful_wait() {
    let (_, sessions) = sessions();
    let new = signed_in(&sessions);
    let session = find(&sessions, &new).unwrap();
    let other = signed_in(&sessions);
    let other = find(&sessions, &other).unwrap();

    sessions.notice(&session, (1..=20).map(|at| at.to_string()).collect());

    assert!(sessions.take_notices(&other).is_empty());
    let kept = sessions.take_notices(&session);
    assert_eq!(kept.len(), NOTICES);
    assert_eq!(kept.last().unwrap(), "20");
    assert!(sessions.take_notices(&session).is_empty());
}
