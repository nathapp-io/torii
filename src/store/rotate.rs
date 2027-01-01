//! What a rotation of the master key does to the store.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

use super::reset::Judged;
use super::{Account, Backend, Store, StoreError};

impl Store {
    /// Seals every secret anew and stores `check`, the new key's check value:
    /// all or nothing. `reseal` gives the secret as the new key seals it, or
    /// `None` when it does not open, which ends the rotation. `judged` is the
    /// check value the caller decided on; with another one stored by now,
    /// nothing is changed. A version that does not know tied secrets does not
    /// start on the database afterwards. Returns how many were sealed.
    pub async fn rotate_master_key(
        &self,
        check: &[u8],
        judged: &[u8],
        reseal: impl Fn(&Account, &[u8]) -> Option<Vec<u8>> + Send + 'static,
    ) -> Result<usize, StoreError> {
        let (text, judged) = (STANDARD.encode(check), Judged::by(judged));
        match &*self.backend {
            Backend::Sqlite(db) => db.rotate_master_key(text, judged, reseal).await,
            Backend::Postgres(db) => db.rotate_master_key(text, judged, reseal).await,
        }
    }

    /// Whether the secrets have been tied to their accounts by a rotation, for
    /// when no key at hand opens the check value that says so.
    pub(crate) async fn secrets_tied(&self) -> Result<bool, StoreError> {
        match &*self.backend {
            Backend::Sqlite(db) => db.secrets_tied().await,
            Backend::Postgres(db) => db.secrets_tied().await,
        }
    }
}
