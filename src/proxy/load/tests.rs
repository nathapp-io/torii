use super::*;

/// The caps of any key and of any project.
type Caps = (Option<u32>, Option<u32>);

fn enter(load: &Arc<Load>, key: i64, project: i64, caps: Caps) -> Result<Slot, (Scope, u32)> {
    load.enter((key, caps.0), (project, caps.1))
}

#[test]
fn a_slot_is_free_again_when_it_is_dropped() {
    let load = Arc::new(Load::default());
    let two = (Some(2), None);
    let first = enter(&load, 1, 9, two).ok().unwrap();
    let _second = enter(&load, 1, 9, two).ok().unwrap();

    assert_eq!(enter(&load, 1, 9, two).err(), Some((Scope::Key(1), 2)));
    assert!(enter(&load, 2, 9, two).is_ok(), "another key has its own");
    assert_eq!(load.under_way(Scope::Key(1)), 2, "a refusal takes none");
    drop(first);

    assert!(enter(&load, 1, 9, two).is_ok());
}

#[test]
fn the_keys_of_a_project_share_its_cap() {
    let load = Arc::new(Load::default());
    let two = (None, Some(2));
    let _one = enter(&load, 1, 9, two).ok().unwrap();
    let _other = enter(&load, 2, 9, two).ok().unwrap();

    assert_eq!(enter(&load, 3, 9, two).err(), Some((Scope::Project(9), 2)));
    assert!(
        enter(&load, 4, 8, two).is_ok(),
        "another project has its own"
    );
    // The key's own place was not taken by what its project refused.
    assert_eq!(load.under_way(Scope::Key(3)), 0);
}

#[test]
fn a_cap_that_comes_later_counts_what_is_under_way() {
    let load = Arc::new(Load::default());
    let slots: Vec<Slot> = (0..3)
        .map(|_| enter(&load, 1, 9, (None, None)).ok().unwrap())
        .collect();

    assert!(enter(&load, 1, 9, (Some(2), None)).is_err());
    drop(slots);
    assert_eq!(load.under_way(Scope::Key(1)), 0);
    assert_eq!(load.under_way(Scope::Project(9)), 0);
}

#[test]
fn memory_is_taken_up_to_the_budget_and_given_back() {
    let load = Arc::new(Load::default());
    let mut one = load.kept(100);
    let mut other = load.kept(100);

    assert!(one.grow(60));
    assert!(!other.grow(41), "more than is left");
    assert_eq!(load.body_bytes(), 60, "a refusal takes nothing");
    assert!(other.grow(40));
    assert!(!one.grow(u64::MAX));
    drop(one);
    assert_eq!(load.body_bytes(), 40);
    drop(other);

    assert_eq!(load.body_bytes(), 0);
}

#[test]
fn many_threads_never_pass_a_cap() {
    let load = Arc::new(Load::default());
    let cap = (Some(5), None);
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                for _ in 0..2000 {
                    let slot = enter(&load, 1, 9, cap);
                    assert!(load.under_way(Scope::Key(1)) <= 5);
                    drop(slot);
                }
            });
        }
    });
    assert_eq!(load.under_way(Scope::Key(1)), 0);
}

#[test]
fn a_full_budget_is_said_once_a_minute() {
    let memory = Memory::default();
    let start = Instant::now();
    let after = |seconds| start + Duration::from_secs(seconds);

    let said = [0, 1, 59, 60, 61, 120].map(|at| memory.is_news(after(at)));

    assert_eq!(said, [true, false, false, true, false, true]);
}

/// So that large requests do not keep the use of others from being read.
#[test]
fn replies_have_memory_of_their_own() {
    let load = Arc::new(Load::default());
    let mut body = load.kept(100);
    assert!(body.grow(100));

    let mut reply = load.for_reply(1, 50, 50);

    assert!(reply.grow(50));
    assert!(!load.for_reply(1, 50, 50).grow(1));
    assert_eq!((load.body_bytes(), load.reply_bytes()), (100, 50));
    drop(reply);
    assert_eq!((load.body_bytes(), load.reply_bytes()), (100, 0));
}

/// A caller that takes its replies slowly holds their memory for as long.
#[test]
fn the_replies_to_one_key_leave_memory_for_those_to_others() {
    let load = Arc::new(Load::default());
    let mut first = load.for_reply(1, 100, 40);
    let mut second = load.for_reply(1, 100, 40);
    assert!(first.grow(30));

    assert!(!second.grow(11), "more than is left of its share");
    assert!(second.grow(10));
    assert!(load.for_reply(2, 100, 40).grow(40));
    assert_eq!(load.reply_bytes(), 40, "a refusal takes nothing");

    drop(first);
    assert!(second.grow(30), "what was given back is there again");
    drop(second);
    assert_eq!(load.reply_bytes(), 0);
    assert!(load.replies.of_keys().is_empty(), "no key is remembered");
}

#[test]
fn a_key_is_short_from_a_refusal_until_half_its_share_is_free() {
    let load = Arc::new(Load::default());
    let mut first = load.for_reply(1, 100, 40);
    let mut second = load.for_reply(1, 100, 40);
    let mut stalled = load.for_reply(1, 100, 40);
    let mut other = load.for_reply(2, 100, 80);
    assert!(first.grow(10) && second.grow(10) && stalled.grow(20));
    assert!(!load.is_short(1), "full, but nothing was refused");

    assert!(!load.for_reply(1, 100, 40).grow(1));
    assert!(load.is_short(1));
    assert!(!load.is_short(2));
    drop(first);
    assert!(load.is_short(1), "less than half is free");
    drop(second);
    assert!(
        !load.is_short(1),
        "one that stalls does not hold up the key"
    );
    drop(stalled);

    // Not of its own doing.
    assert!(other.grow(80));
    assert!(!load.for_reply(1, 100, 40).grow(21));
    assert!(!load.is_short(1));
}

#[test]
fn what_a_refused_reply_gives_back_does_not_end_the_shortage() {
    let load = Arc::new(Load::default());
    let mut held = load.for_reply(1, 100, 40);
    let mut refused = load.for_reply(1, 100, 40);
    assert!(held.grow(20) && refused.grow(10));
    assert!(!refused.grow(20));

    drop(refused);
    assert!(load.is_short(1), "the other still holds as much");

    drop(held);
    assert!(!load.is_short(1));
}
