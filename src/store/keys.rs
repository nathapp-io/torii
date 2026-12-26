//! Gateway keys. Only the SHA-256 of a key is stored.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rusqlite::{OptionalExtension, Row, params};
use sha2::{Digest, Sha256};

use super::{Store, StoreError, is_unique_violation};
use crate::limits::{self, LimitRule};

const KEY_PREFIX: &str = "torii_";
const KEY_RANDOM_BYTES: usize = 32;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GatewayKey {
    pub id: i64,
    pub label: String,
    /// Providers this key may use; `None` allows all of them.
    pub providers: Option<Vec<String>>,
    pub enabled: bool,
}

impl Store {
    /// Creates a key and returns it with its plaintext, which cannot be
    /// recovered later.
    pub fn create_key(
        &self,
        label: &str,
        providers: Option<&[String]>,
    ) -> Result<(GatewayKey, String), StoreError> {
        self.create_key_with_limits(label, providers, &[])
    }

    /// `create_key` for a key that carries limit rules from its first moment,
    /// so it is never stored without them.
    pub fn create_key_with_limits(
        &self,
        label: &str,
        providers: Option<&[String]>,
        rules: &[LimitRule],
    ) -> Result<(GatewayKey, String), StoreError> {
        let limits = stored_limits(rules)?;
        let random: [u8; KEY_RANDOM_BYTES] = rand::random();
        let plain = format!("{KEY_PREFIX}{}", URL_SAFE_NO_PAD.encode(random));
        let list = providers.map(serde_json::to_string).transpose()?;

        let conn = self.conn()?;
        conn.execute(
            "INSERT INTO gateway_keys (label, hash, providers, limits) VALUES (?1, ?2, ?3, ?4)",
            params![label, hash(&plain), list, limits],
        )
        .map_err(|error| {
            if is_unique_violation(&error) {
                StoreError::DuplicateLabel
            } else {
                error.into()
            }
        })?;
        let key = GatewayKey {
            id: conn.last_insert_rowid(),
            label: label.to_string(),
            providers: providers.map(<[String]>::to_vec),
            enabled: true,
        };
        Ok((key, plain))
    }

    /// The key matching `presented`, whether or not it is enabled.
    pub fn find_key(&self, presented: &str) -> Result<Option<GatewayKey>, StoreError> {
        let conn = self.conn()?;
        let row = conn
            .query_row(
                "SELECT id, label, providers, enabled FROM gateway_keys WHERE hash = ?1",
                params![hash(presented)],
                columns,
            )
            .optional()?;
        row.map(gateway_key).transpose()
    }

    pub fn list_keys(&self) -> Result<Vec<GatewayKey>, StoreError> {
        let conn = self.conn()?;
        let mut statement =
            conn.prepare("SELECT id, label, providers, enabled FROM gateway_keys ORDER BY id")?;
        let rows = statement.query_map([], columns)?;
        rows.map(|row| gateway_key(row?)).collect()
    }

    /// Returns false when there is no key with that id.
    pub fn set_key_enabled(&self, id: i64, enabled: bool) -> Result<bool, StoreError> {
        let changed = self.conn()?.execute(
            "UPDATE gateway_keys SET enabled = ?2 WHERE id = ?1",
            params![id, enabled],
        )?;
        Ok(changed > 0)
    }

    /// Replaces the key's limit rules. Returns false when there is no key with
    /// that id.
    pub fn set_key_limits(&self, id: i64, rules: &[LimitRule]) -> Result<bool, StoreError> {
        let list = stored_limits(rules)?;
        let changed = self.conn()?.execute(
            "UPDATE gateway_keys SET limits = ?2 WHERE id = ?1",
            params![id, list],
        )?;
        Ok(changed > 0)
    }

    /// The key's limit rules; none for a key that does not exist. A stored list
    /// that cannot be read is an error, never an absence of limits.
    pub fn key_limits(&self, id: i64) -> Result<Vec<LimitRule>, StoreError> {
        let stored: Option<Option<String>> = self
            .conn()?
            .query_row(
                "SELECT limits FROM gateway_keys WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(json) = stored.flatten() else {
            return Ok(Vec::new());
        };
        serde_json::from_str::<Vec<LimitRule>>(&json)
            .ok()
            .filter(|rules| limits::valid(rules))
            .ok_or(StoreError::LimitList)
    }
}

/// The rules as they are stored: JSON, or nothing when there are none.
fn stored_limits(rules: &[LimitRule]) -> Result<Option<String>, StoreError> {
    if !limits::valid(rules) {
        return Err(StoreError::InvalidLimits);
    }
    (!rules.is_empty())
        .then(|| serde_json::to_string(rules))
        .transpose()
        .map_err(|_| StoreError::InvalidLimits)
}

fn hash(plain: &str) -> [u8; 32] {
    Sha256::digest(plain.as_bytes()).into()
}

type Columns = (i64, String, Option<String>, bool);

fn columns(row: &Row<'_>) -> rusqlite::Result<Columns> {
    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
}

fn gateway_key((id, label, list, enabled): Columns) -> Result<GatewayKey, StoreError> {
    let providers = list.map(|json| serde_json::from_str(&json)).transpose()?;
    Ok(GatewayKey {
        id,
        label,
        providers,
        enabled,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::limits::parse_rule;
    use rusqlite::types::Value;

    /// Every TEXT and BLOB value of every table, as bytes.
    fn stored_values(store: &Store) -> Vec<Vec<u8>> {
        let conn = store.conn().unwrap();
        let tables: Vec<String> = conn
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let mut values = Vec::new();
        for table in tables {
            let mut statement = conn.prepare(&format!("SELECT * FROM {table}")).unwrap();
            let columns = statement.column_count();
            let mut rows = statement.query([]).unwrap();
            while let Some(row) = rows.next().unwrap() {
                for column in 0..columns {
                    match row.get(column).unwrap() {
                        Value::Text(text) => values.push(text.into_bytes()),
                        Value::Blob(blob) => values.push(blob),
                        _ => {}
                    }
                }
            }
        }
        values
    }

    #[test]
    fn created_key_is_found_only_by_its_plaintext() {
        let s = Store::open_in_memory().unwrap();

        let (k, plain) = s.create_key("nax-prod", None).unwrap();

        assert!(plain.starts_with("torii_") && plain.len() == 49);
        assert!(
            plain[6..]
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        );
        assert_eq!(s.find_key(&plain).unwrap().unwrap(), k);
        assert!(s.find_key("torii_wrong").unwrap().is_none());
    }

    #[test]
    fn each_key_gets_its_own_plaintext() {
        let s = Store::open_in_memory().unwrap();

        let (_, first) = s.create_key("a", None).unwrap();
        let (_, second) = s.create_key("b", None).unwrap();

        assert_ne!(first, second);
    }

    #[test]
    fn plaintext_is_not_stored() {
        let s = Store::open_in_memory().unwrap();
        let (_, plain) = s.create_key("nax-prod", None).unwrap();

        let values = stored_values(&s);

        assert!(values.iter().any(|value| value == b"nax-prod"));
        for needle in [plain.as_bytes(), &plain.as_bytes()[6..]] {
            assert!(
                !values
                    .iter()
                    .any(|value| value.windows(needle.len()).any(|w| w == needle))
            );
        }
    }

    #[test]
    fn duplicate_label_is_an_error() {
        let s = Store::open_in_memory().unwrap();
        s.create_key("nax-prod", None).unwrap();

        let result = s.create_key("nax-prod", None);

        assert!(matches!(result, Err(StoreError::DuplicateLabel)));
        assert_eq!(s.list_keys().unwrap().len(), 1);
    }

    #[test]
    fn provider_allow_list_round_trips() {
        let s = Store::open_in_memory().unwrap();
        let some = ["a".to_string(), "b".to_string()];
        let lists: [(&str, Option<&[String]>); 3] =
            [("some", Some(&some)), ("all", None), ("nothing", Some(&[]))];

        for (label, providers) in lists {
            let (created, plain) = s.create_key(label, providers).unwrap();
            let found = s.find_key(&plain).unwrap().unwrap();

            assert_eq!(found, created);
            assert_eq!(found.providers.as_deref(), providers);
        }
        let labels: Vec<String> = s
            .list_keys()
            .unwrap()
            .into_iter()
            .map(|k| k.label)
            .collect();
        assert_eq!(labels, ["some", "all", "nothing"]);
    }

    #[test]
    fn disable_then_find_returns_enabled_false() {
        let s = Store::open_in_memory().unwrap();
        let (k, plain) = s.create_key("nax-prod", None).unwrap();
        assert!(k.enabled);

        assert!(s.set_key_enabled(k.id, false).unwrap());
        assert!(!s.find_key(&plain).unwrap().unwrap().enabled);

        assert!(s.set_key_enabled(k.id, true).unwrap());
        assert!(s.find_key(&plain).unwrap().unwrap().enabled);
        assert!(!s.set_key_enabled(k.id + 1, false).unwrap());
    }

    fn rules(texts: &[&str]) -> Vec<LimitRule> {
        texts.iter().map(|text| parse_rule(text).unwrap()).collect()
    }

    #[test]
    fn limits_round_trip_and_can_be_cleared() {
        let s = Store::open_in_memory().unwrap();
        let (k, _) = s.create_key("a", None).unwrap();
        let (other, _) = s.create_key("b", None).unwrap();
        assert!(s.key_limits(k.id).unwrap().is_empty());
        let set = rules(&["day:requests=2", "week:requests=9", "month:cost=0.5"]);

        assert!(s.set_key_limits(k.id, &set).unwrap());

        assert_eq!(s.key_limits(k.id).unwrap(), set);
        assert!(s.key_limits(other.id).unwrap().is_empty());
        assert!(s.set_key_limits(k.id, &[]).unwrap());
        assert!(s.key_limits(k.id).unwrap().is_empty());
        assert!(!s.set_key_limits(other.id + 1, &set).unwrap());
    }

    #[test]
    fn duplicate_or_impossible_limits_are_refused() {
        let s = Store::open_in_memory().unwrap();
        let (k, _) = s.create_key("a", None).unwrap();
        let kept = rules(&["day:requests=2"]);
        s.set_key_limits(k.id, &kept).unwrap();
        let mut refused = vec![rules(&["day:tokens=1", "day:tokens=2"])];
        for ceiling in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            refused.push(vec![LimitRule {
                ceiling,
                ..kept[0].clone()
            }]);
        }

        for set in refused {
            let result = s.set_key_limits(k.id, &set);

            assert!(matches!(result, Err(StoreError::InvalidLimits)), "{set:?}");
        }
        assert_eq!(s.key_limits(k.id).unwrap(), kept);
    }

    #[test]
    fn an_unreadable_stored_limit_list_is_an_error() {
        let s = Store::open_in_memory().unwrap();
        let (k, _) = s.create_key("a", None).unwrap();
        let rule = r#"{"window":"day","metric":"requests","ceiling":1}"#;
        for stored in [
            "not json".to_string(),
            "{}".to_string(),
            r#"[{"window":"hour","metric":"requests","ceiling":1}]"#.to_string(),
            r#"[{"window":"day","metric":"requests","ceiling":0}]"#.to_string(),
            format!("[{rule},{rule}]"),
        ] {
            s.conn()
                .unwrap()
                .execute("UPDATE gateway_keys SET limits = ?1", [&stored])
                .unwrap();

            let result = s.key_limits(k.id);

            assert!(matches!(result, Err(StoreError::LimitList)), "{stored}");
        }
    }
}
