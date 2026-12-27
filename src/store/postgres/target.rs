//! Where a PostgreSQL store is, read from an address. The address holds the
//! password, so no error here repeats any part of it.

use std::ffi::OsString;
use std::fmt;
use std::fs::File;
use std::net::IpAddr;

use rustls_pki_types::CertificateDer;
use rustls_pki_types::pem::PemObject;
use sqlx::postgres::{PgConnectOptions, PgSslMode};
use url::Url;

/// Settings of sqlx and libpq that torii does not take. They are the only ones
/// an error names: any other name may be a secret typed in the wrong place.
const UNSUPPORTED: &[&str] = &[
    "channel_binding",
    "connect_timeout",
    "dbname",
    "gssencmode",
    "hostaddr",
    "options",
    "password",
    "port",
    "ssl-ca",
    "ssl-cert",
    "ssl-key",
    "ssl-mode",
    "ssl-root-cert",
    "sslcrl",
    "sslnegotiation",
    "statement-cache-capacity",
    "target_session_attrs",
    "user",
];

/// Where a PostgreSQL store is. It holds the password, so it cannot be shown.
pub struct PgTarget(pub(super) PgConnectOptions);

impl fmt::Debug for PgTarget {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("PgTarget(..)")
    }
}

/// Why an address is refused, in words of our own.
#[derive(Debug, thiserror::Error)]
pub enum TargetError {
    #[error("the database address is not a valid URL")]
    NotAUrl,
    #[error("the database address must start with postgres:// or postgresql://")]
    Scheme,
    #[error("the database address names no host")]
    NoHost,
    #[error("the host setting of the database address may only be a socket path")]
    HostSetting,
    #[error("the database address has a setting torii does not know")]
    UnknownSetting,
    #[error("torii does not support the {0} setting in the database address")]
    Unsupported(&'static str),
    #[error(
        "the sslmode in the database address is not one of disable, allow, prefer, require, \
         verify-ca and verify-full"
    )]
    SslMode,
    #[error("the file named by {0} cannot be read")]
    CertificateFile(&'static str),
    /// sqlx would go on without it and say nothing.
    #[error("{0} gives no PEM certificate that can be used")]
    NoCertificate(&'static str),
    #[error("PGSSLROOTCERT is not valid text")]
    RootCertNotText,
    #[error(
        "sslrootcert does nothing in the address of a Unix socket, which has no TLS; leave it out"
    )]
    RootCertOnSocket,
    #[error(
        "a database on another machine needs sslmode verify-full; \
         set TORII_DATABASE_ALLOW_PLAINTEXT=true to connect without encryption"
    )]
    Plaintext,
    #[error(
        "with a root certificate (sslrootcert or PGSSLROOTCERT) the sslmode in the database \
         address may not be disable, allow or prefer; use verify-full or leave it out"
    )]
    UncheckedRootCert,
    #[error("PGHOSTADDR is set, which would send the connection elsewhere; unset it")]
    HostAddress,
    #[error("the database address cannot be used")]
    Refused,
}

/// What the address says about how to connect.
#[derive(Default)]
struct Settings {
    socket: bool,
    /// A root certificate is given, by the address or the environment.
    root_cert: bool,
    ssl_mode: Option<PgSslMode>,
}

impl PgTarget {
    pub fn from_options(options: PgConnectOptions) -> PgTarget {
        PgTarget(options)
    }

    /// Reads a `postgres://` address. A server on another machine is reached
    /// encrypted unless `allow_plaintext` is set and the address asks for less.
    /// With a root certificate, the server's certificate is always checked. A
    /// Unix socket has no TLS, so none of this applies to one.
    pub fn parse(url: &str, allow_plaintext: bool) -> Result<PgTarget, TargetError> {
        PgTarget::read(url, allow_plaintext, |name| std::env::var_os(name))
    }

    /// `parse`, with the variables torii looks at for itself.
    pub(crate) fn read(
        url: &str,
        allow_plaintext: bool,
        var: impl Fn(&str) -> Option<OsString>,
    ) -> Result<PgTarget, TargetError> {
        // Read here first: sqlx logs the value of a setting it does not know.
        let url = Url::parse(url).map_err(|_| TargetError::NotAUrl)?;
        if !matches!(url.scheme(), "postgres" | "postgresql") {
            return Err(TargetError::Scheme);
        }
        let host = url.host_str().unwrap_or_default();
        let mut settings = Settings {
            // A host that starts with an encoded "/" is a socket's directory.
            socket: host.get(..3).is_some_and(|s| s.eq_ignore_ascii_case("%2f")),
            root_cert: false,
            ssl_mode: None,
        };
        for (name, value) in url.query_pairs() {
            settings.take(&name, &value)?;
        }
        if host.is_empty() && !settings.socket {
            return Err(TargetError::NoHost);
        }
        // sqlx takes it from the environment and connects there instead.
        let elsewhere = var("PGHOSTADDR").and_then(|address| address.into_string().ok());
        if elsewhere.is_some_and(|address| address.parse::<IpAddr>().is_ok()) {
            return Err(TargetError::HostAddress);
        }
        if settings.socket {
            if settings.root_cert {
                return Err(TargetError::RootCertOnSocket);
            }
        } else if !settings.root_cert
            && let Some(value) = var("PGSSLROOTCERT")
        {
            // sqlx uses it only when the address names none.
            environment_root(value)?;
            settings.root_cert = true;
        }
        let local = settings.socket || is_loopback(host);
        let ssl_mode = if settings.root_cert {
            checked(settings.ssl_mode)?
        } else {
            match settings.ssl_mode {
                None if local => PgSslMode::Prefer,
                None => PgSslMode::VerifyFull,
                Some(mode) if local || allow_plaintext || encrypts(mode) => mode,
                Some(_) => return Err(TargetError::Plaintext),
            }
        };
        let options: PgConnectOptions = url.as_str().parse().map_err(|_| TargetError::Refused)?;
        // Always set, so that PGSSLMODE decides nothing.
        Ok(PgTarget(options.ssl_mode(ssl_mode)))
    }
}

impl Settings {
    fn take(&mut self, name: &str, value: &str) -> Result<(), TargetError> {
        match name {
            "sslmode" => {
                self.ssl_mode = Some(value.parse().map_err(|_| TargetError::SslMode)?);
            }
            "sslrootcert" => {
                certificate_file("sslrootcert", value)?;
                self.root_cert = true;
            }
            "sslcert" => certificate_file("sslcert", value)?,
            "sslkey" => readable("sslkey", value)?,
            "host" if value.starts_with('/') => self.socket = true,
            "host" => return Err(TargetError::HostSetting),
            "application_name" | "options[search_path]" => {}
            other => {
                let known = UNSUPPORTED.iter().find(|known| {
                    **known == other || (**known == "options" && other.starts_with("options["))
                });
                return Err(match known {
                    Some(known) => TargetError::Unsupported(known),
                    None => TargetError::UnknownSetting,
                });
            }
        }
        Ok(())
    }
}

/// A certificate or key that cannot be read would else show only as a server
/// that cannot be reached. sqlx opens the value as a path.
fn readable(name: &'static str, value: &str) -> Result<(), TargetError> {
    let opened = File::open(value).and_then(|file| file.metadata());
    if opened.is_ok_and(|found| !found.is_dir()) {
        return Ok(());
    }
    Err(TargetError::CertificateFile(name))
}

fn certificate_file(name: &'static str, path: &str) -> Result<(), TargetError> {
    let data = std::fs::read(path).map_err(|_| TargetError::CertificateFile(name))?;
    holds_certificate(name, &data)
}

/// Read as sqlx reads it, which takes what it finds, if that is nothing.
fn holds_certificate(name: &'static str, data: &[u8]) -> Result<(), TargetError> {
    let mut found = CertificateDer::pem_slice_iter(data).peekable();
    if found.peek().is_some() && found.all(|certificate| certificate.is_ok()) {
        return Ok(());
    }
    Err(TargetError::NoCertificate(name))
}

/// PGSSLROOTCERT holds a path or the certificate itself; sqlx tells them apart
/// this way, and ignores a value that is not text.
fn environment_root(value: OsString) -> Result<(), TargetError> {
    const NAME: &str = "PGSSLROOTCERT";
    let value = value
        .into_string()
        .map_err(|_| TargetError::RootCertNotText)?;
    let trimmed = value.trim();
    if trimmed.starts_with("-----BEGIN") && trimmed.ends_with("-----") {
        holds_certificate(NAME, value.as_bytes())
    } else {
        certificate_file(NAME, &value)
    }
}

/// The mode with a root certificate. sqlx does not check the server under
/// `require`. It adds the given root to the system's and cannot leave those
/// out, so only a check of the name too keeps others' certificates out.
fn checked(asked: Option<PgSslMode>) -> Result<PgSslMode, TargetError> {
    match asked {
        None | Some(PgSslMode::Require) => Ok(PgSslMode::VerifyFull),
        Some(mode @ (PgSslMode::VerifyCa | PgSslMode::VerifyFull)) => Ok(mode),
        Some(_) => Err(TargetError::UncheckedRootCert),
    }
}

fn is_loopback(host: &str) -> bool {
    let address = host.trim_matches(['[', ']']).parse::<IpAddr>();
    host.eq_ignore_ascii_case("localhost") || address.is_ok_and(|address| address.is_loopback())
}

/// Whether the mode never sends anything unencrypted.
fn encrypts(mode: PgSslMode) -> bool {
    matches!(
        mode,
        PgSslMode::Require | PgSslMode::VerifyCa | PgSslMode::VerifyFull
    )
}

#[cfg(test)]
mod tests;
