use super::*;
use crate::limits::parse_rule;
use crate::testdb::TestDb;

mod expiry;
mod projects;

#[tokio::test]
async fn created_key_is_found_only_by_its_plaintext() {
    let db = TestDb::temporary().await;
    let s = db.store().await;

    let (k, plain) = s.create_key("nax-prod", None).await.unwrap();

    assert!(plain.starts_with("torii_") && plain.len() == 49);
    assert!(
        plain[6..]
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    );
    assert_eq!(s.find_key(&plain).await.unwrap().unwrap().key, k);
    assert!(s.find_key("torii_wrong").await.unwrap().is_none());
}

#[tokio::test]
async fn each_key_gets_its_own_plaintext() {
    let db = TestDb::temporary().await;
    let s = db.store().await;

    let (_, first) = s.create_key("a", None).await.unwrap();
    let (_, second) = s.create_key("b", None).await.unwrap();

    assert_ne!(first, second);
}

#[tokio::test]
async fn plaintext_is_not_stored() {
    let db = TestDb::temporary().await;
    let s = db.store().await;
    let (_, plain) = s.create_key("nax-prod", None).await.unwrap();

    let values = db.every_text_and_blob().await;

    assert!(values.iter().any(|value| value == b"nax-prod"));
    for needle in [plain.as_bytes(), &plain.as_bytes()[6..]] {
        assert!(
            !values
                .iter()
                .any(|value| value.windows(needle.len()).any(|w| w == needle))
        );
    }
}

#[tokio::test]
async fn duplicate_label_is_an_error() {
    let db = TestDb::temporary().await;
    let s = db.store().await;
    s.create_key("nax-prod", None).await.unwrap();

    let result = s.create_key("nax-prod", None).await;

    assert!(matches!(result, Err(StoreError::DuplicateLabel)));
    assert_eq!(s.list_keys().await.unwrap().len(), 1);
}

#[tokio::test]
async fn provider_allow_list_round_trips() {
    let db = TestDb::temporary().await;
    let s = db.store().await;
    let some = ["a".to_string(), "b".to_string()];
    let lists: [(&str, Option<&[String]>); 3] =
        [("some", Some(&some)), ("all", None), ("nothing", Some(&[]))];

    for (label, providers) in lists {
        let (created, plain) = s.create_key(label, providers).await.unwrap();
        let found = s.find_key(&plain).await.unwrap().unwrap().key;

        assert_eq!(found, created);
        assert_eq!(found.providers.as_deref(), providers);
    }
    let labels: Vec<String> = s
        .list_keys()
        .await
        .unwrap()
        .into_iter()
        .map(|k| k.label)
        .collect();
    assert_eq!(labels, ["some", "all", "nothing"]);
}

#[tokio::test]
async fn disable_then_find_returns_enabled_false() {
    let db = TestDb::temporary().await;
    let s = db.store().await;
    let (k, plain) = s.create_key("nax-prod", None).await.unwrap();
    assert!(k.enabled);

    assert!(s.set_key_enabled(k.id, false).await.unwrap());
    assert!(!s.find_key(&plain).await.unwrap().unwrap().key.enabled);

    assert!(s.set_key_enabled(k.id, true).await.unwrap());
    assert!(s.find_key(&plain).await.unwrap().unwrap().key.enabled);
    assert!(!s.set_key_enabled(k.id + 1, false).await.unwrap());
}

#[tokio::test]
async fn a_found_key_carries_its_limits_or_why_they_cannot_be_read() {
    let db = TestDb::temporary().await;
    let s = db.store().await;
    let set = rules(&["day:requests=2"]);
    let (_, a) = s.create_key_with_limits("a", None, &set).await.unwrap();
    let (_, b) = s.create_key("b", None).await.unwrap();
    let damage = "UPDATE gateway_keys SET limits = 'garbage' WHERE label = 'b'";
    db.execute(damage, damage).await;

    let a = s.find_key(&a).await.unwrap().unwrap();
    let b = s.find_key(&b).await.unwrap().unwrap();

    assert_eq!(a.limits.unwrap(), set);
    assert_eq!(b.key.label, "b");
    assert!(matches!(b.limits, Err(StoreError::LimitList)));
}

fn rules(texts: &[&str]) -> Vec<LimitRule> {
    texts.iter().map(|text| parse_rule(text).unwrap()).collect()
}

#[tokio::test]
async fn limits_round_trip_and_can_be_cleared() {
    let db = TestDb::temporary().await;
    let s = db.store().await;
    let (k, _) = s.create_key("a", None).await.unwrap();
    let (other, _) = s.create_key("b", None).await.unwrap();
    assert!(s.key_limits(k.id).await.unwrap().is_empty());
    let set = rules(&["day:requests=2", "week:requests=9", "month:cost=0.5"]);

    assert!(s.set_key_limits(k.id, &set).await.unwrap());

    assert_eq!(s.key_limits(k.id).await.unwrap(), set);
    assert!(s.key_limits(other.id).await.unwrap().is_empty());
    assert!(s.set_key_limits(k.id, &[]).await.unwrap());
    assert!(s.key_limits(k.id).await.unwrap().is_empty());
    assert!(!s.set_key_limits(other.id + 1, &set).await.unwrap());
}

#[tokio::test]
async fn duplicate_or_impossible_limits_are_refused() {
    let db = TestDb::temporary().await;
    let s = db.store().await;
    let (k, _) = s.create_key("a", None).await.unwrap();
    let kept = rules(&["day:requests=2"]);
    s.set_key_limits(k.id, &kept).await.unwrap();
    let mut refused = vec![rules(&["day:tokens=1", "day:tokens=2"])];
    for ceiling in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        refused.push(vec![LimitRule {
            ceiling,
            ..kept[0].clone()
        }]);
    }

    for set in refused {
        let result = s.set_key_limits(k.id, &set).await;

        assert!(matches!(result, Err(StoreError::InvalidLimits)), "{set:?}");
    }
    assert_eq!(s.key_limits(k.id).await.unwrap(), kept);
}

#[tokio::test]
async fn an_unreadable_stored_limit_list_is_an_error() {
    let db = TestDb::temporary().await;
    let s = db.store().await;
    let (k, _) = s.create_key("a", None).await.unwrap();
    let rule = r#"{"window":"day","metric":"requests","ceiling":1}"#;
    for stored in [
        "not json".to_string(),
        "{}".to_string(),
        r#"[{"window":"hour","metric":"requests","ceiling":1}]"#.to_string(),
        r#"[{"window":"day","metric":"requests","ceiling":0}]"#.to_string(),
        format!("[{rule},{rule}]"),
    ] {
        let damage = format!("UPDATE gateway_keys SET limits = '{stored}'");
        db.execute(&damage, &damage).await;

        let result = s.key_limits(k.id).await;

        assert!(matches!(result, Err(StoreError::LimitList)), "{stored}");
    }
}

#[tokio::test]
async fn a_key_form_commit_failure_rolls_back_the_move_and_limits() {
    let db = TestDb::temporary().await;
    let s = db.store().await;
    let (original, plain) = s.create_key("original", None).await.unwrap();
    let project = s.create_project("destination", None, &[]).await.unwrap();
    let old = s
        .key_listing()
        .await
        .unwrap()
        .pop()
        .unwrap()
        .snapshot
        .unwrap();
    db.execute(
        "CREATE TABLE parent (id INTEGER PRIMARY KEY);
         CREATE TABLE child (parent_id INTEGER REFERENCES parent (id) DEFERRABLE INITIALLY DEFERRED);
         CREATE TRIGGER fail_commit AFTER UPDATE OF limits ON gateway_keys
         BEGIN INSERT INTO child VALUES (1); END;",
        "CREATE FUNCTION fail_commit() RETURNS trigger LANGUAGE plpgsql AS
         $$ BEGIN RAISE check_violation; END $$;
         CREATE CONSTRAINT TRIGGER fail_commit AFTER UPDATE ON gateway_keys
         DEFERRABLE INITIALLY DEFERRED FOR EACH ROW WHEN (NEW.limits IS NOT NULL)
         EXECUTE FUNCTION fail_commit();",
    ).await;
    if !db.is_postgres() {
        s.conn()
            .unwrap()
            .execute_batch("PRAGMA foreign_keys = ON")
            .unwrap();
    }
    let change = KeyChange {
        label: Some("moved".into()),
        project: Some(project.name),
        ..Default::default()
    };
    let rules = [parse_rule("day:requests=5").unwrap()];
    let result = s.save_key(old, change, project.id, Some(&rules)).await;
    assert!(
        matches!(result, Err(StoreError::Sqlite(_) | StoreError::Postgres(_))),
        "{result:?}"
    );
    let found = s.find_key(&plain).await.unwrap().unwrap();
    assert_eq!(found.key, original);
    assert!(found.limits.unwrap().is_empty());
}
