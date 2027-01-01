//! Sealing the accounts' secrets with the master key. Since a database had its
//! key rotated, each secret is tied to its account: copied into the row of
//! another one it does not open, so that whoever can write to the database
//! cannot have it sent to another provider.

use zeroize::Zeroizing;

use crate::secret::{MasterKey, SecretError};
use crate::store::{Account, AccountKind};

/// What is sealed and stored for a later start to open.
const MASTER_CHECK: &[u8] = b"torii master key check";
/// What the check value of a database with tied secrets is tied to. It tells
/// them apart: nobody can make one of these without the key.
const CHECK_OWNER: &[u8] = b"torii master key check, secrets are tied";

/// The account a secret belongs to, by what never changes while it has one.
/// Not its id, which an account that is being added does not have yet.
#[derive(Clone, Copy)]
pub struct Owner<'a> {
    pub kind: AccountKind,
    pub provider: &'a str,
    pub name: &'a str,
}

impl<'a> From<&'a Account> for Owner<'a> {
    fn from(account: &'a Account) -> Owner<'a> {
        Owner {
            kind: account.kind,
            provider: &account.provider,
            name: &account.name,
        }
    }
}

impl Owner<'_> {
    /// Each part has its length before it, so no two owners read the same.
    fn label(&self) -> Vec<u8> {
        let parts = [self.kind.stored(), self.provider, self.name];
        let mut label = b"torii account secret".to_vec();
        for part in parts {
            label.extend_from_slice(&(part.len() as u64).to_be_bytes());
            label.extend_from_slice(part.as_bytes());
        }
        label
    }
}

/// The master key, and the way this database's secrets are sealed with it.
/// Deliberately not `Debug`.
pub struct Sealer {
    key: MasterKey,
    tied: bool,
}

impl Sealer {
    pub fn new(key: MasterKey, tied: bool) -> Sealer {
        Sealer { key, tied }
    }

    /// The sealer of the database whose check value is `check`, or the key back
    /// when it is not that database's.
    pub fn of_database(key: MasterKey, check: &[u8]) -> Result<Sealer, MasterKey> {
        let found = [true, false].into_iter().find(|tied| {
            let plain = key.open_for(check_owner(*tied), check);
            plain.is_ok_and(|plain| *plain == MASTER_CHECK)
        });
        match found {
            Some(tied) => Ok(Sealer { key, tied }),
            None => Err(key),
        }
    }

    /// Whether `check` is a check value of this key, however it is sealed.
    pub(crate) fn opens(&self, check: &[u8]) -> bool {
        opens(&self.key, check)
    }

    /// A check value for this key, to be stored.
    pub fn check_value(&self) -> Vec<u8> {
        self.key.seal_for(check_owner(self.tied), MASTER_CHECK)
    }

    pub(crate) fn key(&self) -> &MasterKey {
        &self.key
    }

    pub(crate) fn into_key(self) -> MasterKey {
        self.key
    }

    pub fn is_tied(&self) -> bool {
        self.tied
    }

    pub fn seal<'a>(&self, owner: impl Into<Owner<'a>>, plain: &[u8]) -> Vec<u8> {
        self.key.seal_for(&self.label(owner.into()), plain)
    }

    pub fn open<'a>(
        &self,
        owner: impl Into<Owner<'a>>,
        sealed: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>, SecretError> {
        self.key.open_for(&self.label(owner.into()), sealed)
    }

    fn label(&self, owner: Owner<'_>) -> Vec<u8> {
        match self.tied {
            true => owner.label(),
            false => Vec::new(),
        }
    }
}

/// Whether `check` is a check value of `key`, however it is sealed.
pub(crate) fn opens(key: &MasterKey, check: &[u8]) -> bool {
    [true, false]
        .iter()
        .any(|tied| key.open_for(check_owner(*tied), check).is_ok())
}

fn check_owner(tied: bool) -> &'static [u8] {
    match tied {
        true => CHECK_OWNER,
        false => b"",
    }
}

#[cfg(test)]
mod tests;
