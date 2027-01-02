use std::time::UNIX_EPOCH;

use super::*;
use crate::limits::parse_rule;
use crate::store::{Scope, postgres, sqlite};
use crate::testdb::{Cell, TestDb};

mod commit;

fn rules(texts: &[&str]) -> Vec<LimitRule> {
    texts.iter().map(|text| parse_rule(text).unwrap()).collect()
}

fn list(providers: &[&str]) -> Vec<String> {
    providers.iter().map(|name| name.to_string()).collect()
}

fn default_project() -> Project {
    Project {
        id: 1,
        name: DEFAULT_PROJECT.to_string(),
        providers: None,
        enabled: true,
    }
}

async fn fresh() -> (TestDb, Store) {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    (db, store)
}

/// The listing, read as these tests compare it: a list that cannot be read is
/// an error of the whole call.
impl Store {
    async fn list_projects(&self) -> Result<Vec<Project>, StoreError> {
        let listed = self.project_listing().await?.into_iter().map(|row| {
            Ok(Project {
                id: row.id,
                name: row.name,
                providers: row.providers?,
                enabled: row.enabled,
            })
        });
        listed.collect()
    }

    async fn project_limits(&self, id: i64) -> Result<Vec<LimitRule>, StoreError> {
        let mut listed = self.project_listing().await?.into_iter();
        let found = listed.find(|project| project.id == id);
        found.ok_or(StoreError::NoSuchProject)?.limits
    }
}

async fn named(store: &Store, name: &str) -> Option<Project> {
    let all = store.list_projects().await.unwrap();
    all.into_iter().find(|project| project.name == name)
}

/// Sets the database up as the version before projects left it, holding two
/// keys, the usage of each, and nothing of projects.
async fn database_before_projects(db: &TestDb) {
    let (steps, mark, hashes) = if db.is_postgres() {
        (&postgres::MIGRATIONS[..1], "", [r"'\x01'", r"'\x02'"])
    } else {
        (
            &sqlite::MIGRATIONS[..4],
            "PRAGMA user_version = 4;",
            ["x'01'", "x'02'"],
        )
    };
    let data = format!(
        r#"INSERT INTO gateway_keys (label, hash, providers, limits, enabled)
           VALUES ('app', {}, '["prov"]',
               '[{{"window":"day","metric":"requests","ceiling":5.0}}]', TRUE),
               ('old', {}, NULL, NULL, FALSE);
           INSERT INTO ledger (at, key_id, provider, wire, status, latency_ms, completed,
               input_tokens, cost_usd, uid)
           VALUES (1, 1, 'prov', 'opaque', 200, 1, TRUE, 10, 0.5, 'a'),
               (1, 2, 'prov', 'opaque', 200, 1, TRUE, 20, 0.25, 'b'),
               (1, 2, 'prov', 'opaque', 200, 1, TRUE, 30, 0.25, 'c');
           {mark}"#,
        hashes[0], hashes[1]
    );
    let sql = format!("{}\n{data}", steps.join("\n"));
    db.execute(&sql, &sql).await;
}

#[tokio::test]
async fn an_upgraded_database_puts_every_key_in_the_default_project() {
    let db = TestDb::temporary().await;
    database_before_projects(&db).await;

    let s = db.store().await;

    assert_eq!(s.list_projects().await.unwrap(), [default_project()]);
    assert!(s.project_limits(1).await.unwrap().is_empty());
    let keys = s.list_keys().await.unwrap();
    let kept: Vec<_> = keys
        .into_iter()
        .map(|key| (key.id, key.label, key.providers, key.enabled))
        .collect();
    assert_eq!(
        kept,
        [
            (1, "app".to_string(), Some(list(&["prov"])), true),
            (2, "old".to_string(), None, false),
        ]
    );
    assert_eq!(s.key_limits(1).await.unwrap(), rules(&["day:requests=5"]));
    assert!(s.key_limits(2).await.unwrap().is_empty());
    for (key, requests, tokens, cost) in [(1, 1, 10, 0.5), (2, 2, 50, 0.5)] {
        let totals = &s.totals(&[(Scope::Key(key), UNIX_EPOCH)]).await.unwrap()[0];
        assert_eq!(
            (totals.requests, totals.tokens, totals.cost_usd),
            (requests, tokens, cost),
            "key {key}"
        );
    }
    let placed = db
        .rows("SELECT project_id, deleted FROM gateway_keys ORDER BY id")
        .await;
    let in_the_default = || vec![Cell::Int(1), Cell::Int(0)];
    assert_eq!(placed, [in_the_default(), in_the_default()]);
}

#[tokio::test]
async fn a_version_from_before_projects_refuses_the_database() {
    let new = TestDb::temporary().await;
    let upgraded = TestDb::temporary().await;
    database_before_projects(&upgraded).await;

    for db in [new, upgraded] {
        drop(db.store().await);

        let mark = db
            .rows("SELECT value FROM meta WHERE name = 'oldest_compatible'")
            .await;

        // Above the steps such a version knows: 4 on SQLite, 1 on PostgreSQL.
        let expected = if db.is_postgres() { "2" } else { "5" };
        assert_eq!(mark[0][0].text().as_deref(), Some(expected));
    }
}

#[tokio::test]
async fn a_project_round_trips() {
    let (_db, s) = fresh().await;
    let set = rules(&["day:requests=2", "month:cost=0.5"]);
    let providers = list(&["a"]);

    let made = s.create_project("b", Some(&providers), &set).await.unwrap();
    for name in ["a_b", "B", "a-b"] {
        s.create_project(name, None, &[]).await.unwrap();
    }

    assert_eq!(made.name, "b");
    assert_eq!(made.providers, Some(providers));
    assert!(made.enabled);
    assert_eq!(named(&s, "b").await, Some(made.clone()));
    assert_eq!(s.project_limits(made.id).await.unwrap(), set);
    let all = s.list_projects().await.unwrap();
    let names: Vec<_> = all.into_iter().map(|project| project.name).collect();
    assert_eq!(names, ["B", "a-b", "a_b", "b", "default"]);

    s.set_project_enabled("b", false).await.unwrap();
    s.set_project_limits("b", &[]).await.unwrap();

    assert!(!named(&s, "b").await.unwrap().enabled);
    assert!(named(&s, "B").await.unwrap().enabled);
    assert!(s.project_limits(made.id).await.unwrap().is_empty());
}

#[tokio::test]
async fn impossible_project_limits_are_refused() {
    let (_db, s) = fresh().await;
    let twice = rules(&["day:tokens=1", "day:tokens=2"]);
    let kept = rules(&["day:requests=2"]);
    s.set_project_limits(DEFAULT_PROJECT, &kept).await.unwrap();

    let made = s.create_project("p", None, &twice).await;
    let set = s.set_project_limits(DEFAULT_PROJECT, &twice).await;

    assert!(matches!(made, Err(StoreError::InvalidLimits)), "{made:?}");
    assert!(matches!(set, Err(StoreError::InvalidLimits)), "{set:?}");
    assert_eq!(s.list_projects().await.unwrap(), [default_project()]);
    assert_eq!(s.project_limits(1).await.unwrap(), kept);
}

#[tokio::test]
async fn an_unreadable_stored_project_list_is_an_error() {
    let (db, s) = fresh().await;
    let damage = "UPDATE projects SET providers = 'garbage', limits = 'garbage'";
    db.execute(damage, damage).await;

    let listed = s.list_projects().await;
    let limits = s.project_limits(1).await;

    assert!(
        matches!(listed, Err(StoreError::ProviderList(_))),
        "{listed:?}"
    );
    assert!(matches!(limits, Err(StoreError::LimitList)), "{limits:?}");
}

#[tokio::test]
async fn names_are_unique_until_deleted() {
    let (db, s) = fresh().await;
    let first = s.create_project("p", None, &[]).await.unwrap();
    s.create_project("q", None, &[]).await.unwrap();

    let again = s.create_project("p", None, &[]).await;
    let renamed = s.edit_project("q", Some("p"), None).await;
    let taken = s.edit_project("q", Some(DEFAULT_PROJECT), None).await;

    assert!(
        matches!(again, Err(StoreError::DuplicateProject)),
        "{again:?}"
    );
    assert!(matches!(renamed, Err(StoreError::DuplicateProject)));
    assert!(matches!(taken, Err(StoreError::DuplicateProject)));
    s.edit_project("p", Some("p"), None).await.unwrap();

    s.delete_project("p").await.unwrap();

    assert_eq!(named(&s, "p").await, None);
    let row = db
        .rows(&format!(
            "SELECT name, enabled, deleted FROM projects WHERE id = {}",
            first.id
        ))
        .await;
    let gone = Cell::Text(format!("p#{}", first.id));
    assert_eq!(row, [vec![gone, Cell::Int(0), Cell::Int(1)]]);
    let second = s.create_project("p", None, &[]).await.unwrap();
    assert!(second.id > first.id);
    // Deleted twice over, the two keep names of their own.
    s.delete_project("p").await.unwrap();
}

#[tokio::test]
async fn a_project_with_keys_is_not_deleted() {
    let (db, s) = fresh().await;
    let project = s.create_project("p", None, &[]).await.unwrap();
    s.create_key("a", None).await.unwrap();
    let put = format!("UPDATE gateway_keys SET project_id = {}", project.id);
    db.execute(&put, &put).await;

    let refused = s.delete_project("p").await;

    assert!(
        matches!(refused, Err(StoreError::ProjectInUse)),
        "{refused:?}"
    );
    assert_eq!(named(&s, "p").await, Some(project));
    let delete = "UPDATE gateway_keys SET deleted = TRUE";
    db.execute(delete, delete).await;
    s.delete_project("p").await.unwrap();
    assert_eq!(named(&s, "p").await, None);
}

#[tokio::test]
async fn the_default_project_stays() {
    let (_db, s) = fresh().await;
    assert_eq!(s.list_projects().await.unwrap(), [default_project()]);

    let renamed = s.edit_project(DEFAULT_PROJECT, Some("other"), None).await;
    let deleted = s.delete_project(DEFAULT_PROJECT).await;

    assert!(
        matches!(renamed, Err(StoreError::DefaultProject)),
        "{renamed:?}"
    );
    assert!(matches!(deleted, Err(StoreError::DefaultProject)));
    assert_eq!(s.list_projects().await.unwrap(), [default_project()]);

    let set = rules(&["day:requests=1"]);
    let only = Providers::Only(list(&["a"]));
    s.edit_project(DEFAULT_PROJECT, Some(DEFAULT_PROJECT), Some(only))
        .await
        .unwrap();
    s.set_project_limits(DEFAULT_PROJECT, &set).await.unwrap();
    s.set_project_enabled(DEFAULT_PROJECT, false).await.unwrap();

    let changed = Project {
        providers: Some(list(&["a"])),
        enabled: false,
        ..default_project()
    };
    assert_eq!(s.list_projects().await.unwrap(), [changed]);
    assert_eq!(s.project_limits(1).await.unwrap(), set);
}

#[tokio::test]
async fn editing_leaves_out_what_is_not_given() {
    let (_db, s) = fresh().await;
    let set = rules(&["day:requests=1"]);
    let made = s
        .create_project("p", Some(&list(&["a"])), &set)
        .await
        .unwrap();
    s.set_project_enabled("p", false).await.unwrap();
    let before = Project {
        enabled: false,
        ..made
    };

    s.edit_project("p", None, None).await.unwrap();
    assert_eq!(named(&s, "p").await, Some(before.clone()));

    s.edit_project("p", Some("q"), None).await.unwrap();
    let renamed = Project {
        name: "q".to_string(),
        ..before
    };
    assert_eq!(named(&s, "q").await, Some(renamed.clone()));

    let only = Providers::Only(list(&["b", "c"]));
    s.edit_project("q", None, Some(only)).await.unwrap();
    let narrowed = Project {
        providers: Some(list(&["b", "c"])),
        ..renamed.clone()
    };
    assert_eq!(named(&s, "q").await, Some(narrowed));

    s.edit_project("q", None, Some(Providers::All))
        .await
        .unwrap();
    let lifted = Project {
        providers: None,
        ..renamed
    };
    assert_eq!(named(&s, "q").await, Some(lifted));
    assert_eq!(s.project_limits(before.id).await.unwrap(), set);
}

#[tokio::test]
async fn an_unknown_or_deleted_project_is_no_such_project() {
    let (_db, s) = fresh().await;
    let gone = s.create_project("gone", None, &[]).await.unwrap();
    s.delete_project("gone").await.unwrap();
    let kept_name = format!("gone#{}", gone.id);

    for name in ["never", "gone", kept_name.as_str()] {
        let results = [
            s.edit_project(name, None, None).await,
            s.edit_project(name, Some("new"), Some(Providers::All))
                .await,
            s.set_project_limits(name, &[]).await,
            s.set_project_enabled(name, true).await,
            s.delete_project(name).await,
        ];
        for result in results {
            assert!(
                matches!(result, Err(StoreError::NoSuchProject)),
                "{name}: {result:?}"
            );
        }
    }
    for id in [gone.id, gone.id + 1] {
        let result = s.project_limits(id).await;
        assert!(
            matches!(result, Err(StoreError::NoSuchProject)),
            "{id}: {result:?}"
        );
    }
    assert_eq!(s.list_projects().await.unwrap(), [default_project()]);
}

#[tokio::test]
async fn regression_project_save_checks_identity_and_previous_values() {
    let (_db, store) = fresh().await;
    let id = store.create_project("app", None, &[]).await.unwrap().id;
    let listed = store.project_listing().await.unwrap();
    let old = listed
        .into_iter()
        .find(|p| p.id == id)
        .unwrap()
        .snapshot
        .unwrap();
    let newer = rules(&["day:requests=10"]);
    store.set_project_limits("app", &newer).await.unwrap();
    assert!(
        !store
            .save_project(old.clone(), Some("stale".into()), None, Some(&[]))
            .await
            .unwrap()
    );
    assert_eq!(store.project_limits(id).await.unwrap(), newer);
    store.set_project_limits("app", &[]).await.unwrap();
    store
        .edit_project("app", Some("moved"), None)
        .await
        .unwrap();
    let other = store.create_project("app", None, &[]).await.unwrap();
    assert!(
        !store
            .save_project(old, None, None, Some(&newer))
            .await
            .unwrap()
    );
    assert!(store.project_limits(other.id).await.unwrap().is_empty());
    assert!(store.project_limits(id).await.unwrap().is_empty());
}
