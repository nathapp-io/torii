use super::*;

/// 2027-01-15, 08:00:00 UTC.
fn now() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000)
}

#[test]
fn a_name_gives_its_time_back() {
    assert_eq!(time_of(&name_at(now())), Some(now()));
    for no_time in [
        "torii-20270230T080000Z",
        "torii-20270115T240000Z",
        "torii-20270115T086000Z",
        "torii-20270115T080060Z",
        "torii-20270115",
        ".torii-20270115T080000Z.tmp-0",
    ] {
        assert_eq!(time_of(no_time), None, "{no_time}");
    }
}

#[test]
fn the_newest_is_whole_and_not_from_the_future() {
    let folder = tempfile::TempDir::new().unwrap();
    let hour = Duration::from_secs(3600);
    let make = |name: &str, whole: bool| {
        let dir = folder.path().join(name);
        fs::create_dir(&dir).unwrap();
        if whole {
            fs::write(dir.join(DATABASE), "x").unwrap();
        }
    };
    assert_eq!(newest(folder.path(), now()).unwrap(), None);

    make(&name_at(now() - 9 * hour), true);
    make(&name_at(now() - 5 * hour), true);
    make(&name_at(now() - 2 * hour), false);
    make(&name_at(now() + hour), true);
    make(&format!(".{}{WORK}0", name_at(now() - hour)), true);
    make("zz-other", true);

    let found = newest(folder.path(), now()).unwrap();
    assert_eq!(found, Some(now() - 5 * hour));
    assert!(newest(&folder.path().join("gone"), now()).is_err());
}
