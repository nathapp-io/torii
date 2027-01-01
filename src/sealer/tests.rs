use super::*;

const ONE: Owner<'_> = Owner {
    kind: AccountKind::ApiKey,
    provider: "prov",
    name: "one",
};

#[test]
fn a_tied_secret_opens_for_its_own_account_only() {
    let sealer = Sealer::new(MasterKey::generate(), true);

    let sealed = sealer.seal(ONE, b"sk-real");

    assert_eq!(*sealer.open(ONE, &sealed).unwrap(), b"sk-real");
    let others = [
        Owner { name: "two", ..ONE },
        Owner {
            provider: "other",
            ..ONE
        },
        Owner {
            kind: AccountKind::ChatGpt,
            ..ONE
        },
        // The same letters, divided in another place.
        Owner {
            provider: "provo",
            name: "ne",
            ..ONE
        },
    ];
    for other in others {
        assert!(sealer.open(other, &sealed).is_err());
    }
}

/// What every version before sealed, and what it can still open.
#[test]
fn without_ties_a_secret_is_sealed_as_it_always_was() {
    let key = MasterKey::generate();
    let same = MasterKey::generate();
    let old = key.seal(b"sk-real");
    let sealer = Sealer::new(key, false);

    assert_eq!(*sealer.open(ONE, &old).unwrap(), b"sk-real");
    let new = sealer.seal(ONE, b"sk-new");
    assert_eq!(*sealer.key.open(&new).unwrap(), b"sk-new");
    assert!(same.open(&new).is_err());
}

#[test]
fn the_check_value_says_whether_secrets_are_tied() {
    for tied in [true, false] {
        let check = Sealer::new(MasterKey::generate(), tied);
        let value = check.check_value();
        let found = Sealer::of_database(check.key, &value).ok().unwrap();
        assert_eq!(found.is_tied(), tied);
        assert!(Sealer::of_database(MasterKey::generate(), &value).is_err());
    }
}

#[test]
fn a_secret_is_no_check_value() {
    let sealer = Sealer::new(MasterKey::generate(), false);
    let secret = sealer.seal(ONE, b"sk-real");

    assert!(Sealer::of_database(sealer.key, &secret).is_err());
}
