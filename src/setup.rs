//! Where `serve` finds its database and master key: in the home directory,
//! unless the environment says otherwise.

use std::ffi::OsString;
use std::path::PathBuf;

use crate::paths::Home;
use crate::store::{PgTarget, TargetError};

const URL: &str = "TORII_DATABASE_URL";
const URL_FILE: &str = "TORII_DATABASE_URL_FILE";
const ALLOW_PLAINTEXT: &str = "TORII_DATABASE_ALLOW_PLAINTEXT";
const MASTER_KEY_FILE: &str = "TORII_MASTER_KEY_FILE";
const CONFIG_FILE: &str = "TORII_CONFIG_FILE";
const LOG_FILE: &str = "TORII_LOG_FILE";

/// What `serve` runs on. It may hold a password, so it cannot be shown.
pub struct Setup {
    pub home: Home,
    /// A PostgreSQL server; SQLite in `home` without one.
    pub database: Option<PgTarget>,
    pub master_key_file: Option<PathBuf>,
    /// The config file to read, which a reload reads again; `config.toml` in
    /// `home` without one, so that it can be mounted elsewhere, read-only.
    pub config_file: Option<PathBuf>,
}

/// No error repeats the value of a variable.
#[derive(Debug, thiserror::Error)]
pub enum SetupError {
    #[error("set TORII_DATABASE_URL or TORII_DATABASE_URL_FILE, not both")]
    BothAddresses,
    #[error("TORII_DATABASE_URL is not valid UTF-8")]
    NotText,
    /// The path is not shown: the address itself may be there by mistake.
    #[error("cannot read the file named by TORII_DATABASE_URL_FILE: {0}")]
    AddressFile(std::io::Error),
    #[error("TORII_LOG_FILE must be an absolute path")]
    LogFile,
    #[error(transparent)]
    Target(#[from] TargetError),
}

impl Setup {
    /// SQLite and the master key in `home`.
    pub fn at(home: Home) -> Setup {
        Setup {
            home,
            database: None,
            master_key_file: None,
            config_file: None,
        }
    }

    /// `Setup::at(Home::resolve())` changed by the environment. An empty
    /// variable is unset.
    pub fn from_env() -> Result<Setup, SetupError> {
        Setup::read(Home::resolve(), |name| std::env::var_os(name))
    }

    fn read(home: Home, var: impl Fn(&str) -> Option<OsString>) -> Result<Setup, SetupError> {
        let set = |name| var(name).filter(|value| !value.is_empty());
        let address = match (set(URL), set(URL_FILE)) {
            (Some(_), Some(_)) => return Err(SetupError::BothAddresses),
            (Some(url), None) => Some(url.into_string().map_err(|_| SetupError::NotText)?),
            (None, Some(path)) => {
                let text = std::fs::read_to_string(path).map_err(SetupError::AddressFile)?;
                Some(text.trim().to_string())
            }
            (None, None) => None,
        };
        let plaintext = set(ALLOW_PLAINTEXT).is_some_and(|value| value == "true");
        let database = address.map(|url| PgTarget::read(&url, plaintext, &var));
        Ok(Setup {
            database: database.transpose()?,
            master_key_file: set(MASTER_KEY_FILE).map(PathBuf::from),
            config_file: set(CONFIG_FILE).map(PathBuf::from),
            ..Setup::at(home)
        })
    }
}

/// The config file of a torii in `home`. Apart from `Setup`, which fails when the
/// address of the database cannot be read.
pub fn config_file(home: &Home) -> PathBuf {
    let path = std::env::var_os(CONFIG_FILE).filter(|value| !value.is_empty());
    path.map_or_else(|| home.config(), PathBuf::from)
}

/// Where `serve` writes its log; stderr without one. Apart from `Setup`, as the
/// log comes first. A relative path would depend on where torii is started.
pub fn log_file() -> Result<Option<PathBuf>, SetupError> {
    let path = std::env::var_os(LOG_FILE).filter(|value| !value.is_empty());
    match path.map(PathBuf::from) {
        Some(path) if !path.is_absolute() => Err(SetupError::LogFile),
        path => Ok(path),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    use super::*;

    const URL: &str = "postgres://u:hunter2@127.0.0.1/db";

    fn read(variables: &[(&str, &str)]) -> Result<Setup, SetupError> {
        let variables: HashMap<_, _> = variables.iter().copied().collect();
        let home = Home { dir: "/h".into() };
        Setup::read(home, |name| variables.get(name).map(OsString::from))
    }

    fn refusal(variables: &[(&str, &str)]) -> String {
        let error = read(variables).err().unwrap();
        format!("{error} {error:?}")
    }

    #[test]
    fn without_variables_the_database_and_key_are_in_the_home() {
        let setup = read(&[]).unwrap();

        assert!(setup.database.is_none() && setup.master_key_file.is_none());
        assert_eq!(setup.home.dir, PathBuf::from("/h"));
    }

    #[test]
    fn the_address_comes_from_the_variable_or_its_file() {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), format!("  {URL}\n\n")).unwrap();
        let path = file.path().to_str().unwrap();

        for variables in [
            ("TORII_DATABASE_URL", URL),
            ("TORII_DATABASE_URL_FILE", path),
        ] {
            assert!(
                read(&[variables]).unwrap().database.is_some(),
                "{variables:?}"
            );
        }
    }

    #[test]
    fn both_the_address_and_its_file_is_an_error() {
        let text = refusal(&[
            ("TORII_DATABASE_URL", URL),
            ("TORII_DATABASE_URL_FILE", "/hunter3"),
        ]);

        assert!(text.contains("not both"), "{text}");
        assert!(!text.contains("hunter"), "{text}");
    }

    #[test]
    fn an_empty_variable_counts_as_unset() {
        let setup = read(&[
            ("TORII_DATABASE_URL", ""),
            ("TORII_DATABASE_URL_FILE", ""),
            ("TORII_MASTER_KEY_FILE", ""),
        ])
        .unwrap();
        assert!(setup.database.is_none() && setup.master_key_file.is_none());

        let one = read(&[("TORII_DATABASE_URL", URL), ("TORII_DATABASE_URL_FILE", "")]);
        assert!(one.unwrap().database.is_some());
    }

    #[test]
    fn plaintext_is_permitted_by_true_only() {
        let url = (
            "TORII_DATABASE_URL",
            "postgres://u@db.example/db?sslmode=disable",
        );

        let permitted = |value| read(&[url, ("TORII_DATABASE_ALLOW_PLAINTEXT", value)]).is_ok();

        assert!(permitted("true"));
        for other in ["", "TRUE", "1", "yes", "false"] {
            assert!(!permitted(other), "{other}");
        }
    }

    #[test]
    fn an_address_given_in_place_of_its_file_is_not_shown() {
        let text = refusal(&[("TORII_DATABASE_URL_FILE", URL)]);

        assert!(text.contains("TORII_DATABASE_URL_FILE"), "{text}");
        assert!(!text.contains("hunter"), "{text}");
    }

    #[test]
    fn an_address_that_is_not_text_is_not_shown() {
        let home = Home { dir: "/h".into() };
        let bytes = [b"hunter2".as_slice(), &[0xff]].concat();

        let read = Setup::read(home, |name| {
            (name == "TORII_DATABASE_URL").then(|| OsString::from_vec(bytes.clone()))
        });

        let error = read.err().unwrap();
        let text = format!("{error} {error:?}");
        assert!(!text.contains("hunter"), "{text}");
    }

    /// The address is read with the variables `Setup` is read with, so that
    /// no test depends on those of the process.
    #[test]
    fn the_root_certificate_variable_comes_from_the_same_source() {
        let url = ("TORII_DATABASE_URL", "postgres://u@db.example/db");

        let text = refusal(&[url, ("PGSSLROOTCERT", "/absent")]);

        assert!(text.contains("PGSSLROOTCERT"), "{text}");
    }

    #[test]
    fn the_master_key_file_is_taken_from_its_variable() {
        let setup = read(&[("TORII_MASTER_KEY_FILE", "/k")]).unwrap();

        assert_eq!(setup.master_key_file, Some(PathBuf::from("/k")));
    }

    #[test]
    fn the_config_file_is_taken_from_its_variable() {
        let setup = read(&[("TORII_CONFIG_FILE", "/c.toml")]).unwrap();

        assert_eq!(setup.config_file, Some(PathBuf::from("/c.toml")));
    }

    #[test]
    fn an_empty_config_file_variable_names_no_file() {
        let setup = read(&[("TORII_CONFIG_FILE", "")]).unwrap();

        assert_eq!(setup.config_file, None);
    }
}
