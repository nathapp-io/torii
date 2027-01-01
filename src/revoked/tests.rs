use super::*;

fn says(status: u16) -> Says {
    Says::of(StatusCode::from_u16(status).ok())
}

const UNAUTHORIZED: Says = Says::Refused { unauthorized: true };
const FORBIDDEN: Says = Says::Refused {
    unauthorized: false,
};

#[test]
fn only_a_good_answer_and_a_refusal_say_something() {
    for (status, expected) in [
        (200, Says::Works),
        (302, Says::Nothing),
        (401, UNAUTHORIZED),
        (403, FORBIDDEN),
        (404, Says::Nothing),
        (429, Says::Nothing),
        (503, Says::Nothing),
    ] {
        assert_eq!(says(status), expected, "{status}");
    }
    assert_eq!(Says::of(None), Says::Nothing);
}

#[test]
fn a_key_is_refused_only_when_every_header_is() {
    assert_eq!(UNAUTHORIZED.and(UNAUTHORIZED), UNAUTHORIZED);
    assert_eq!(UNAUTHORIZED.and(FORBIDDEN), FORBIDDEN);
    assert_eq!(FORBIDDEN.and(Says::Works), Says::Works);
    assert_eq!(UNAUTHORIZED.and(Says::Nothing), Says::Nothing);
    assert_eq!(Says::Nothing.and(UNAUTHORIZED), Says::Nothing);
}

#[test]
fn a_good_answer_counts_where_a_made_up_key_gets_none() {
    for (status, expected) in [
        (200, Says::Unread),
        (400, Says::Works),
        (401, Says::Works),
        (403, Says::Works),
        (402, Says::Nothing),
        (408, Says::Nothing),
        (429, Says::Nothing),
        (302, Says::Nothing),
        (500, Says::Nothing),
    ] {
        let made_up = StatusCode::from_u16(status).ok();
        assert_eq!(Says::beside(made_up), expected, "{status}");
    }
    assert_eq!(Says::beside(None), Says::Nothing);
}

#[test]
fn a_header_that_is_not_read_changes_nothing() {
    for says in [Says::Works, UNAUTHORIZED, FORBIDDEN, Says::Nothing] {
        assert_eq!(Says::Unread.and(says), says);
        assert_eq!(says.and(Says::Unread), says);
    }
}
