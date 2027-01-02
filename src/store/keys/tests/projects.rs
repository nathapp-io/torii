//! Keys in projects: what may be changed, replaced and deleted.

use std::time::{Duration, UNIX_EPOCH};

use super::super::*;
use super::rules;
use crate::store::{DEFAULT_PROJECT, GroupBy, LedgerRow, Scope};
use crate::testdb::{Cell, TestDb};
use crate::usage::Usage;
use crate::wire::Wire;

fn list(providers: &[&str]) -> Vec<String> {
    providers.iter().map(|name| name.to_string()).collect()
}

fn only(providers: &[&str]) -> Option<Providers> {
    Some(Providers::Only(list(providers)))
}

fn into(project: &str) -> KeyChange {
    KeyChange {
        project: Some(project.to_string()),
        ..KeyChange::default()
    }
}

fn narrowed(providers: &[&str]) -> KeyChange {
    KeyChange {
        providers: only(providers),
        ..KeyChange::default()
    }
}

/// A store with the project `p`, which allows only the provider `a`.
async fn with_project() -> (TestDb, Store) {
    let db = TestDb::temporary().await;
    let s = db.store().await;
    s.create_project("p", Some(&list(&["a"])), &[])
        .await
        .unwrap();
    (db, s)
}

fn not_in_project<T: std::fmt::Debug>(result: Result<T, StoreError>, provider: &str) {
    assert!(
        matches!(&result, Err(StoreError::ProviderNotInProject(name)) if name == provider),
        "{result:?}"
    );
}

/// Stores one request of ten tokens made with the key.
async fn used(s: &Store, key_id: i64) {
    s.record(LedgerRow {
        at: UNIX_EPOCH,
        key_id,
        project_id: 0,
        tag: None,
        provider: "a".to_string(),
        account_id: None,
        wire: Wire::AnthropicMessages,
        model: None,
        status: 200,
        latency_ms: 1,
        completed: true,
        usage: Usage {
            input: Some(10),
            ..Usage::default()
        },
        cost_usd: None,
        billable: false,
        provider_request_id: None,
    });
    assert!(s.flush(Duration::from_secs(10)).await);
}

async fn requests(s: &Store, key_id: i64) -> u64 {
    let of = [(Scope::Key(key_id), UNIX_EPOCH)];
    s.totals(&of).await.unwrap()[0].requests
}

#[tokio::test]
async fn a_key_may_not_name_a_provider_its_project_lacks() {
    let (_db, s) = with_project().await;

    let lacking = s.create_key_in("p", "b", Some(&list(&["b"])), &[]).await;
    let first = s
        .create_key_in("p", "c", Some(&list(&["a", "c", "b"])), &[])
        .await;

    not_in_project(lacking.map(|(key, _)| key), "b");
    not_in_project(first.map(|(key, _)| key), "c");
    assert!(s.list_keys().await.unwrap().is_empty());
    let nowhere = s.create_key_in("q", "q", None, &[]).await;
    assert!(matches!(nowhere, Err(StoreError::NoSuchProject)));
    let (named, _) = s
        .create_key_in("p", "a", Some(&list(&["a"])), &[])
        .await
        .unwrap();
    let (open, _) = s.create_key_in("p", "all", None, &[]).await.unwrap();
    assert_eq!(named.project, "p");
    assert_eq!(s.list_keys().await.unwrap(), [named.clone(), open]);

    let edited = s.edit_key(named.id, narrowed(&["b"])).await;

    not_in_project(edited, "b");
    assert_eq!(s.list_keys().await.unwrap()[0], named);
    let lifted = KeyChange {
        providers: Some(Providers::All),
        ..KeyChange::default()
    };
    s.edit_key(named.id, lifted).await.unwrap();
    assert_eq!(s.list_keys().await.unwrap()[0].providers, None);
    s.edit_key(named.id, narrowed(&["a"])).await.unwrap();
    assert_eq!(s.list_keys().await.unwrap()[0], named);
}

#[tokio::test]
async fn a_key_cannot_move_where_its_providers_are_missing() {
    let (_db, s) = with_project().await;
    let (key, _) = s.create_key("k", Some(&list(&["b"]))).await.unwrap();
    let (open, _) = s.create_key("open", None).await.unwrap();
    assert_eq!(key.project, DEFAULT_PROJECT);
    let both = KeyChange {
        label: Some("new".to_string()),
        ..into("p")
    };

    not_in_project(s.edit_key(key.id, both.clone()).await, "b");
    let taken = KeyChange {
        label: Some("k".to_string()),
        ..into("p")
    };
    let taken = s.edit_key(open.id, taken).await;
    let nowhere = s.edit_key(key.id, into("q")).await;

    assert!(
        matches!(taken, Err(StoreError::DuplicateLabel)),
        "{taken:?}"
    );
    assert!(matches!(nowhere, Err(StoreError::NoSuchProject)));
    assert_eq!(s.list_keys().await.unwrap(), [key.clone(), open.clone()]);

    let repaired = KeyChange {
        providers: only(&["a"]),
        ..both
    };
    s.edit_key(key.id, repaired).await.unwrap();
    s.edit_key(open.id, into("p")).await.unwrap();

    let moved = GatewayKey {
        label: "new".to_string(),
        project: "p".to_string(),
        providers: Some(list(&["a"])),
        ..key
    };
    let open = GatewayKey {
        project: "p".to_string(),
        ..open
    };
    assert_eq!(s.list_keys().await.unwrap(), [moved, open]);
}

#[tokio::test]
async fn narrowing_a_project_does_not_block_a_rename() {
    let (_db, s) = with_project().await;
    let named = list(&["b"]);
    s.create_project("q", Some(&named), &[]).await.unwrap();
    let (key, _) = s.create_key_in("q", "k", Some(&named), &[]).await.unwrap();
    let narrower = Some(Providers::Only(list(&["a"])));
    s.edit_project("q", None, narrower).await.unwrap();
    let renamed = KeyChange {
        label: Some("new".to_string()),
        ..KeyChange::default()
    };

    s.edit_key(key.id, renamed).await.unwrap();

    let renamed = GatewayKey {
        label: "new".to_string(),
        ..key
    };
    assert_eq!(s.list_keys().await.unwrap(), std::slice::from_ref(&renamed));
    // Naming the project or the providers is held to the list as before.
    not_in_project(s.edit_key(renamed.id, into("q")).await, "b");
    not_in_project(s.edit_key(renamed.id, narrowed(&["b"])).await, "b");
}

#[tokio::test]
async fn an_unreadable_list_stops_an_edit_that_would_keep_it() {
    let (db, s) = with_project().await;
    let (key, _) = s.create_key("k", Some(&list(&["a"]))).await.unwrap();
    let damage = "UPDATE gateway_keys SET providers = 'garbage'";
    db.execute(damage, damage).await;
    let renamed = KeyChange {
        label: Some("new".to_string()),
        ..KeyChange::default()
    };

    for change in [renamed, into("p")] {
        let kept = s.edit_key(key.id, change).await;

        assert!(matches!(kept, Err(StoreError::ProviderList(_))), "{kept:?}");
    }
    s.edit_key(key.id, narrowed(&["a"])).await.unwrap();

    let damage = "UPDATE projects SET providers = 'garbage' WHERE name = 'p'";
    db.execute(damage, damage).await;
    let moved = s.edit_key(key.id, into("p")).await;
    let made = s.create_key_in("p", "m", Some(&list(&["a"])), &[]).await;

    assert!(
        matches!(moved, Err(StoreError::ProviderList(_))),
        "{moved:?}"
    );
    assert!(matches!(made, Err(StoreError::ProviderList(_))));
    assert_eq!(s.list_keys().await.unwrap()[0].project, DEFAULT_PROJECT);
}

#[tokio::test]
async fn replacing_keeps_everything_but_the_secret() {
    let (db, s) = with_project().await;
    let set = rules(&["day:requests=2"]);
    let (key, old) = s
        .create_key_in("p", "app", Some(&list(&["a"])), &set)
        .await
        .unwrap();
    used(&s, key.id).await;

    let new = s.replace_key(key.id).await.unwrap();

    assert!(new.starts_with("torii_") && new.len() == 49 && new != old);
    assert!(s.find_key(&old).await.unwrap().is_none());
    let found = s.find_key(&new).await.unwrap().unwrap();
    assert_eq!(found.key, key);
    assert_eq!(found.limits.unwrap(), set);
    assert_eq!(found.project.providers, Some(list(&["a"])));
    assert!(found.project.enabled);
    assert!(found.project.limits.unwrap().is_empty());
    assert_eq!(requests(&s, key.id).await, 1);
    let secret = &new.as_bytes()[6..];
    let values = db.every_text_and_blob().await;
    assert!(
        !values
            .iter()
            .any(|value| value.windows(secret.len()).any(|w| w == secret))
    );
    assert!(s.set_key_enabled(key.id, false).await.unwrap());
    let third = s.replace_key(key.id).await.unwrap();
    assert!(s.find_key(&new).await.unwrap().is_none());
    assert!(!s.find_key(&third).await.unwrap().unwrap().key.enabled);
}

#[tokio::test]
async fn a_deleted_key_is_gone_but_counted() {
    let db = TestDb::temporary().await;
    let s = db.store().await;
    let set = rules(&["day:requests=2"]);
    let (key, plain) = s.create_key_with_limits("app", None, &set).await.unwrap();
    used(&s, key.id).await;
    let stored = "SELECT label, enabled, deleted, hash FROM gateway_keys";
    let before = db.rows(stored).await;

    s.delete_key(key.id).await.unwrap();

    assert!(s.find_key(&plain).await.unwrap().is_none());
    assert!(s.list_keys().await.unwrap().is_empty());
    assert!(!s.set_key_enabled(key.id, true).await.unwrap());
    assert!(!s.set_key_limits(key.id, &[]).await.unwrap());
    assert!(s.key_limits(key.id).await.unwrap().is_empty());
    for id in [key.id, key.id + 1] {
        let results = [
            s.edit_key(id, KeyChange::default()).await,
            s.edit_key(id, into(DEFAULT_PROJECT)).await,
            s.replace_key(id).await.map(drop),
            s.delete_key(id).await,
        ];
        for result in results {
            assert!(
                matches!(result, Err(StoreError::NoSuchKey)),
                "{id}: {result:?}"
            );
        }
    }
    let after = db.rows(stored).await;
    let label = Cell::Text(format!("app#{}", key.id));
    assert_eq!(after[0][..3], [label, Cell::Int(0), Cell::Int(1)]);
    assert_ne!(after[0][3], before[0][3]);
    assert!(matches!(&after[0][3], Cell::Bytes(hash) if hash.len() == 32));
    assert_eq!(requests(&s, key.id).await, 1);
    let rows = db.rows("SELECT COUNT(*) FROM ledger").await;
    assert_eq!(rows[0][0], Cell::Int(1));
}

#[tokio::test]
async fn a_label_is_free_after_deletion() {
    let db = TestDb::temporary().await;
    let s = db.store().await;
    let (first, _) = s.create_key("app", None).await.unwrap();
    used(&s, first.id).await;
    s.delete_key(first.id).await.unwrap();

    let (second, _) = s.create_key("app", None).await.unwrap();

    assert!(second.id > first.id);
    assert_eq!(requests(&s, second.id).await, 0);
    used(&s, second.id).await;
    let report = s.report(GroupBy::Key, UNIX_EPOCH).await.unwrap();
    let groups: Vec<_> = report
        .into_iter()
        .map(|row| (row.group, row.totals.requests))
        .collect();
    let gone = format!("app#{} (deleted)", first.id);
    assert_eq!(groups, [("app".to_string(), 1), (gone, 1)]);
}

#[tokio::test]
async fn a_key_never_lands_in_a_deleted_project() {
    let db = TestDb::temporary().await;
    let s = db.store().await;
    for round in 0..20 {
        let name = format!("p{round}");
        s.create_project(&name, None, &[]).await.unwrap();
        let creating = tokio::spawn({
            let (s, name) = (s.clone(), name.clone());
            async move { s.create_key_in(&name, &name, None, &[]).await }
        });
        let deleting = tokio::spawn({
            let (s, name) = (s.clone(), name.clone());
            async move { s.delete_project(&name).await }
        });

        let created = creating.await.unwrap().map(|(key, _)| key.project);
        let deleted = deleting.await.unwrap();

        match (&created, &deleted) {
            (Ok(_), Err(StoreError::ProjectInUse)) => {}
            (Err(StoreError::NoSuchProject), Ok(_)) => {}
            _ => panic!("round {round}: {created:?}, {deleted:?}"),
        }
    }
}
