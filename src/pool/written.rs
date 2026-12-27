//! The order in which accounts were given secrets, held against the arrival of
//! requests. A count, as a clock can be set back. It is kept in memory: what
//! another instance writes to the same PostgreSQL database is not seen, and
//! several instances are not supported yet.

use std::collections::HashMap;

use crate::store::Account;

#[derive(Default)]
pub(super) struct Written {
    count: u64,
    /// The count at the last replacement, by account id.
    replaced: HashMap<i64, u64>,
    /// The count at the last addition, by provider and account name: an account
    /// has no id before it is stored.
    added: HashMap<(String, String), u64>,
}

impl Written {
    pub(super) fn count(&self) -> u64 {
        self.count
    }

    pub(super) fn add(&mut self, provider: &str, name: &str) {
        self.count += 1;
        let account = (provider.to_string(), name.to_string());
        self.added.insert(account, self.count);
    }

    pub(super) fn replace(&mut self, account_id: i64) {
        self.count += 1;
        self.replaced.insert(account_id, self.count);
    }

    pub(super) fn after(&self, account: &Account, count: u64) -> bool {
        let name = (account.provider.clone(), account.name.clone());
        let marks = [self.replaced.get(&account.id), self.added.get(&name)];
        marks.into_iter().flatten().any(|mark| *mark > count)
    }
}
