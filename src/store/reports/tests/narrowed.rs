//! A report of some of the requests, and one with two groupings.

use super::*;
use crate::store::ReportOf;

struct Fixture {
    store: Store,
    app: i64,
    stays: i64,
    account: i64,
    // Held so that the database lives as long as the store.
    _db: TestDb,
}

/// Four requests: two of a key in `app`, of which one names no model and went
/// to provider `other`; one of a deleted key in `app`; and one of a key in
/// `default`, which alone was answered by the account.
async fn fixture() -> Fixture {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    let app = store.create_project("app", None, &[]).await.unwrap().id;
    let account = store.add_account("prov", "one", b"secret").await.unwrap();
    let stays = key_in(&store, "app", "a").await;
    let deleted = key_in(&store, "app", "b").await;
    let other = key_in(&store, "default", "c").await;
    let rows = [
        used(stays, Some(0.5)),
        LedgerRow {
            provider: "other".to_string(),
            model: None,
            ..used(stays, None)
        },
        LedgerRow {
            model: Some("n".to_string()),
            ..used(deleted, Some(0.25))
        },
        LedgerRow {
            account_id: Some(account.id),
            ..used(other, Some(8.0))
        },
    ];
    for one in rows {
        store.record(one);
    }
    store.delete_key(deleted).await.unwrap();
    Fixture {
        store,
        app,
        stays,
        account: account.id,
        _db: db,
    }
}

impl Fixture {
    /// The names of each row and its requests.
    async fn usage(
        &self,
        by: GroupBy,
        then: Option<GroupBy>,
        of: ReportOf,
    ) -> Vec<(String, Option<String>, u64)> {
        let rows = self.store.usage(by, then, UNIX_EPOCH, of).await.unwrap();
        rows.into_iter()
            .map(|row| (row.group, row.then, row.totals.requests))
            .collect()
    }

    async fn keys(&self, of: ReportOf) -> Vec<(String, u64)> {
        let rows = self.usage(GroupBy::Key, None, of).await;
        rows.into_iter().map(|(key, _, n)| (key, n)).collect()
    }
}

fn pairs(list: &[(&str, u64)]) -> Vec<(String, u64)> {
    list.iter().map(|(g, n)| (g.to_string(), *n)).collect()
}

#[tokio::test]
async fn a_report_of_everything_is_the_plain_report() {
    let f = fixture().await;

    let all = f.keys(ReportOf::default()).await;

    assert_eq!(all, pairs(&[("a", 2), ("b#2 (deleted)", 1), ("c", 1)]));
    let plain = f.store.report(GroupBy::Key, UNIX_EPOCH).await.unwrap();
    assert!(plain.iter().all(|row| row.then.is_none()));
}

#[tokio::test]
async fn a_report_counts_only_what_is_asked_for() {
    let f = fixture().await;
    let of = |change: fn(&mut ReportOf, &Fixture)| {
        let mut of = ReportOf::default();
        change(&mut of, &f);
        of
    };

    let key = f.keys(of(|of, f| of.key = Some(f.stays))).await;
    let project = f.keys(of(|of, f| of.project = Some(f.app))).await;
    let account = f.keys(of(|of, f| of.account = Some(f.account))).await;
    let provider = f.keys(of(|of, _| of.provider = Some("other".into()))).await;
    let model = f.keys(of(|of, _| of.model = Some("m".into()))).await;
    let no_model = f.keys(of(|of, _| of.model = Some("-".into()))).await;
    let live = f.keys(of(|of, _| of.live_keys = true)).await;
    let two = of(|of, f| {
        of.project = Some(f.app);
        of.model = Some("m".into());
    });

    assert_eq!(key, pairs(&[("a", 2)]));
    assert_eq!(project, pairs(&[("a", 2), ("b#2 (deleted)", 1)]));
    assert_eq!(account, pairs(&[("c", 1)]));
    assert_eq!(provider, pairs(&[("a", 1)]));
    assert_eq!(model, pairs(&[("a", 1), ("c", 1)]));
    assert_eq!(no_model, pairs(&[("a", 1)]));
    assert_eq!(live, pairs(&[("a", 2), ("c", 1)]));
    assert_eq!(f.keys(two).await, pairs(&[("a", 1)]));
}

#[tokio::test]
async fn text_that_is_asked_for_is_never_part_of_the_statement() {
    let f = fixture().await;
    let odd = ReportOf {
        provider: Some("x' OR '1'='1".to_string()),
        model: Some("m'; DROP TABLE ledger; --".to_string()),
        ..ReportOf::default()
    };

    assert_eq!(f.keys(odd).await, []);
    assert_eq!(f.keys(ReportOf::default()).await.len(), 3);
}

#[tokio::test]
async fn a_report_with_two_groupings_has_a_row_for_each_pair() {
    let f = fixture().await;
    let triple = |by: &str, then: &str, n| (by.to_string(), Some(then.to_string()), n);

    let by_key = f
        .usage(GroupBy::Key, Some(GroupBy::Model), ReportOf::default())
        .await;
    let by_project = f
        .usage(
            GroupBy::Project,
            Some(GroupBy::Provider),
            ReportOf {
                live_keys: true,
                ..ReportOf::default()
            },
        )
        .await;

    assert_eq!(
        by_key,
        [
            triple("a", "-", 1),
            triple("a", "m", 1),
            triple("b#2 (deleted)", "n", 1),
            triple("c", "m", 1),
        ]
    );
    assert_eq!(
        by_project,
        [
            triple("app", "other", 1),
            triple("app", "prov", 1),
            triple("default", "prov", 1),
        ]
    );
}

#[tokio::test]
async fn two_groupings_add_up_to_one() {
    let f = fixture().await;
    let groupings = [
        GroupBy::Key,
        GroupBy::Provider,
        GroupBy::Account,
        GroupBy::Model,
        GroupBy::Tag,
        GroupBy::Project,
    ];

    for by in groupings {
        let whole = f.usage(by, None, ReportOf::default()).await;
        for then in groupings.into_iter().filter(|then| *then != by) {
            let split = f.usage(by, Some(then), ReportOf::default()).await;
            let mut summed: Vec<(String, Option<String>, u64)> = Vec::new();
            for (group, _, requests) in split {
                match summed.last_mut() {
                    Some(last) if last.0 == group => last.2 += requests,
                    _ => summed.push((group, None, requests)),
                }
            }
            assert_eq!(summed, whole, "{by:?} then {then:?}");
        }
    }
}

#[tokio::test]
async fn every_filter_together_takes_what_all_of_them_hold() {
    let f = fixture().await;
    let other = key_in(&f.store, "default", "d").await;
    // The one row that all five hold, and one that each filter alone leaves out.
    let wanted = LedgerRow {
        account_id: Some(f.account),
        model: Some("wanted".to_string()),
        ..used(f.stays, Some(1.0))
    };
    let unlike: [fn(&mut LedgerRow, i64); 4] = [
        |row, other| row.key_id = other,
        |row, _| row.account_id = None,
        |row, _| row.provider = "other".to_string(),
        |row, _| row.model = Some("m".to_string()),
    ];
    f.store.record(wanted.clone());
    for change in unlike {
        let mut row = wanted.clone();
        change(&mut row, other);
        f.store.record(row);
    }
    let all = ReportOf {
        key: Some(f.stays),
        project: Some(f.app),
        account: Some(f.account),
        provider: Some("prov".to_string()),
        model: Some("wanted".to_string()),
        live_keys: true,
    };

    assert_eq!(f.keys(all.clone()).await, pairs(&[("a", 1)]));
    // In another project the key has nothing.
    let default = f.store.project_listing().await.unwrap();
    let default = default.iter().find(|one| one.name == "default").unwrap();
    let elsewhere = ReportOf {
        project: Some(default.id),
        ..all
    };
    assert_eq!(f.keys(elsewhere).await, []);
}

#[tokio::test]
async fn a_key_that_has_no_row_is_not_a_live_one() {
    let f = fixture().await;
    f.store.record(used(999, Some(1.0)));
    let live = ReportOf {
        live_keys: true,
        ..ReportOf::default()
    };

    let all = f.keys(ReportOf::default()).await;

    assert!(all.contains(&("#999".to_string(), 1)), "{all:?}");
    assert_eq!(f.keys(live).await, pairs(&[("a", 2), ("c", 1)]));
}
