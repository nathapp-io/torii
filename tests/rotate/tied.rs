//! After a rotation a secret belongs to its account.

use torii::sealer::{Owner, Sealer};
use torii::secret::MasterKey;
use torii::store::AccountKind;

use super::Set;
use super::support::row;

#[tokio::test]
async fn a_secret_copied_to_another_account_does_not_open() {
    let set = Set::up().await;
    assert_eq!(set.rotate().code, Some(0));
    let sql =
        "UPDATE accounts SET secret = (SELECT secret FROM accounts WHERE id = 2) WHERE id = 1";
    set.fresh.db.execute(sql, sql).await;

    let served = set.serve();

    let listed = set.done(&["account", "list"], b"").stdout;
    assert!(
        row(&listed, "one").contains(&"unreadable".to_string()),
        "{listed}"
    );
    // The request goes on to the account whose secret it is.
    assert_eq!(set.secret_sent(&served).await, "sk-marker-two");
}

#[tokio::test]
async fn new_and_replaced_secrets_are_tied_too() {
    let set = Set::up().await;
    assert_eq!(set.rotate().code, Some(0));
    let served = set.serve();

    set.done(&["account", "replace", "1"], b"sk-marker-new\n");
    set.done(&["account", "add", "prov", "three"], b"sk-marker-three\n");

    assert_eq!(set.secret_sent(&served).await, "sk-marker-new");
    let sealer = set.sealer(&set.fresh.key_path()).await.unwrap();
    for account in set.fresh.store.list_accounts(None).await.unwrap() {
        let sealed = set.fresh.secret(account.id).await;
        assert!(sealer.open(&account, &sealed).is_ok(), "{}", account.name);
        let other = Owner {
            name: "else",
            ..Owner::from(&account)
        };
        assert!(sealer.open(other, &sealed).is_err(), "{}", account.name);
    }
}

/// A sign-in, and the mark that its refresh has not been settled, which must
/// not be lost: its token may be spent.
#[tokio::test]
async fn a_sign_in_and_the_state_of_its_refresh_are_kept() {
    let set = Set::up().await;
    let store = &set.fresh.store;
    let sealed = set.old.seal(b"tokens");
    let check = store.master_check().await.unwrap();
    let signed = store
        .sign_in_account("codex", "me", &sealed, check.as_deref())
        .await
        .unwrap();
    assert!(
        store
            .claim_refresh(signed.id, "holder", 1, 100)
            .await
            .unwrap()
    );
    assert!(
        store
            .fence_refresh(signed.id, "holder", &sealed, 2)
            .await
            .unwrap()
    );

    assert_eq!(set.rotate().code, Some(0));

    let (enabled, sealed, fenced) = store.account_state(signed.id).await.unwrap().unwrap();
    assert!(enabled && fenced);
    assert_eq!(signed.kind, AccountKind::ChatGpt);
    let sealer = set.sealer(&set.fresh.key_path()).await.unwrap();
    assert_eq!(*sealer.open(&signed, &sealed).unwrap(), b"tokens");
}

/// Otherwise the accounts added after it would not be.
#[tokio::test]
async fn a_reset_afterwards_keeps_the_ties() {
    let set = Set::up().await;
    assert_eq!(set.rotate().code, Some(0));
    let lost = MasterKey::load(&set.fresh.key_path()).unwrap();
    for kept in set.files(super::KEPT) {
        std::fs::remove_file(kept).unwrap();
    }
    set.fresh.new_key();

    let dry = set.fresh.reset(&[]);
    let ran = set.fresh.reset(&["--discard-secrets"]);

    assert!(
        dry.stderr.contains("may only have been changed"),
        "{}",
        dry.stderr
    );
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    // The key from before the rotation is one like any other from now on.
    let sql = "SELECT value FROM meta WHERE name = 'master_check_before'";
    assert!(set.fresh.db.rows(sql).await.is_empty());
    let check = set.fresh.store.master_check().await.unwrap().unwrap();
    assert!(Sealer::of_database(lost, &check).is_err());
    assert!(set.sealer(&set.fresh.key_path()).await.unwrap().is_tied());
    let served = set.serve();
    set.done(&["account", "replace", "1"], b"sk-marker-new\n");
    assert_eq!(set.secret_sent(&served).await, "sk-marker-new");
}

/// Whoever upgrades can still go back.
#[tokio::test]
async fn nothing_is_tied_and_older_versions_go_on_until_it_is_run() {
    let set = Set::up().await;
    let oldest = "SELECT value FROM meta WHERE name = 'oldest_compatible'";
    let before = set.fresh.db.rows(oldest).await;

    assert!(!set.sealer(&set.fresh.key_path()).await.unwrap().is_tied());
    assert!(set.old.open(&set.fresh.secret(1).await).is_ok());
    assert_eq!(set.rotate().code, Some(0));

    let after = set.fresh.db.rows(oldest).await;
    let known = match set.fresh.db.is_postgres() {
        true => ("2", "8"),
        false => ("5", "10"),
    };
    let read = |rows: &Vec<Vec<super::common::Cell>>| rows[0][0].text().unwrap();
    assert_eq!((read(&before).as_str(), read(&after).as_str()), known);
}
