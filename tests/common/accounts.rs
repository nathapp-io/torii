//! Accounts put straight into the database, whatever the master key check value
//! says. The library has no call for that.

use super::TestDb;

impl TestDb {
    /// An enabled account after the provider's others, holding `sealed` as it
    /// is. Returns its id. The names go into the statement as they are, and the
    /// database must have torii's tables.
    pub async fn add_account(&self, provider: &str, name: &str, sealed: &[u8]) -> i64 {
        let hex: String = sealed.iter().map(|byte| format!("{byte:02x}")).collect();
        let insert = |secret: String| {
            format!(
                "INSERT INTO accounts (provider, name, kind, secret, position)
                 SELECT '{provider}', '{name}', 'api_key', {secret},
                     COALESCE(MAX(position) + 1, 0)
                 FROM accounts WHERE provider = '{provider}'"
            )
        };
        let sqlite = insert(format!("X'{hex}'"));
        let postgres = insert(format!("decode('{hex}', 'hex')"));
        self.execute(&sqlite, &postgres).await;
        let added =
            format!("SELECT id FROM accounts WHERE provider = '{provider}' AND name = '{name}'");
        self.rows(&added).await[0][0].int().expect("an id")
    }
}
