//! Where the gateway keeps its config, database, master key and admin socket.

use std::ffi::OsString;
use std::fs::{DirBuilder, Permissions};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::PathBuf;

const HOME_MODE: u32 = 0o700;
const OTHERS: u32 = 0o077;

#[derive(Debug, thiserror::Error)]
pub enum HomeError {
    #[error("home directory {} is not an absolute path; set TORII_HOME to one", .0.display())]
    Relative(PathBuf),
    #[error("cannot create home directory {}: {cause}", path.display())]
    Create {
        path: PathBuf,
        cause: std::io::Error,
    },
    #[error("cannot restrict home directory {} to its owner: {cause}", path.display())]
    Restrict {
        path: PathBuf,
        cause: std::io::Error,
    },
}

pub struct Home {
    pub dir: PathBuf,
}

impl Home {
    /// `$TORII_HOME`, or `~/.torii` when it is unset or empty.
    pub fn resolve() -> Home {
        Home::from_vars(std::env::var_os("TORII_HOME"), std::env::home_dir())
    }

    fn from_vars(torii_home: Option<OsString>, user_home: Option<PathBuf>) -> Home {
        let dir = match torii_home.filter(|value| !value.is_empty()) {
            Some(value) => PathBuf::from(value),
            None => user_home.unwrap_or_default().join(".torii"),
        };
        Home { dir }
    }

    /// A relative path is refused: it would depend on where the command runs.
    pub fn check_absolute(&self) -> Result<(), HomeError> {
        if !self.dir.is_absolute() {
            return Err(HomeError::Relative(self.dir.clone()));
        }
        Ok(())
    }

    /// Takes any access by group or others away from the directory, and says
    /// whether there was some.
    pub fn restrict(&self) -> Result<bool, HomeError> {
        let failed = |source| HomeError::Restrict {
            path: self.dir.clone(),
            cause: source,
        };
        let metadata = std::fs::metadata(&self.dir).map_err(failed)?;
        if metadata.permissions().mode() & OTHERS == 0 {
            return Ok(false);
        }
        let private = Permissions::from_mode(HOME_MODE);
        std::fs::set_permissions(&self.dir, private).map_err(failed)?;
        Ok(true)
    }

    /// Creates the directory, for its owner only, when it does not exist.
    pub fn ensure(&self) -> Result<(), HomeError> {
        self.check_absolute()?;
        DirBuilder::new()
            .recursive(true)
            .mode(HOME_MODE)
            .create(&self.dir)
            .map_err(|source| HomeError::Create {
                path: self.dir.clone(),
                cause: source,
            })
    }

    pub fn config(&self) -> PathBuf {
        self.dir.join("config.toml")
    }

    /// What `torii alerts check` has told, for its next run.
    pub fn alerts_check(&self) -> PathBuf {
        self.dir.join("alerts-check.json")
    }

    pub fn db(&self) -> PathBuf {
        self.dir.join("gateway.db")
    }

    pub fn master_key(&self) -> PathBuf {
        self.dir.join("master.key")
    }

    pub fn admin_sock(&self) -> PathBuf {
        self.dir.join("admin.sock")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    const CHILD_MARKER: &str = "TORII_PATHS_TEST_CHILD";

    // Env vars are process-global, so `resolve` is exercised in a child process
    // instead of mutating this one while other tests run.
    #[test]
    fn resolve_honours_torii_home() {
        if std::env::var_os(CHILD_MARKER).is_some() {
            assert_eq!(Home::resolve().dir, PathBuf::from("/srv/torii-test"));
            return;
        }
        let exe = std::env::current_exe().unwrap();
        let output = Command::new(exe)
            .args(["--exact", "paths::tests::resolve_honours_torii_home"])
            .env(CHILD_MARKER, "1")
            .env("TORII_HOME", "/srv/torii-test")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{stdout}");
        assert!(stdout.contains("1 passed"), "{stdout}");
    }

    #[test]
    fn falls_back_to_dot_torii_under_the_user_home() {
        let user_home = Some(PathBuf::from("/home/u"));
        for unset in [None, Some(OsString::new())] {
            let home = Home::from_vars(unset, user_home.clone());
            assert_eq!(home.dir, PathBuf::from("/home/u/.torii"));
        }
    }

    #[test]
    fn files_live_inside_the_home_directory() {
        let home = Home {
            dir: PathBuf::from("/h"),
        };
        assert_eq!(home.config(), PathBuf::from("/h/config.toml"));
        assert_eq!(home.db(), PathBuf::from("/h/gateway.db"));
        assert_eq!(home.master_key(), PathBuf::from("/h/master.key"));
        assert_eq!(home.admin_sock(), PathBuf::from("/h/admin.sock"));
    }
}
