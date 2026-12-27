use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::process::Command;

use sqlx::postgres::PgSslMode;

use super::*;

/// Enough for a certificate to be found in it.
const PEM: &str = "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n";

/// `PgTarget::parse` with no variable of this process: only those given.
fn read(
    url: &str,
    allow_plaintext: bool,
    root_in_environment: Option<OsString>,
) -> Result<PgTarget, TargetError> {
    PgTarget::read(url, allow_plaintext, |name| {
        let given = root_in_environment.clone();
        given.filter(|_| name == "PGSSLROOTCERT")
    })
}

fn parse(url: &str, allow_plaintext: bool) -> Result<PgTarget, TargetError> {
    read(url, allow_plaintext, None)
}

/// The sslmode the connection will use, or `None` for a refusal.
fn mode(url: &str, allow_plaintext: bool) -> Option<String> {
    let target = parse(url, allow_plaintext).ok()?;
    Some(format!("{:?}", target.0.get_ssl_mode()))
}

fn file_holding(data: &[u8]) -> tempfile::NamedTempFile {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), data).unwrap();
    file
}

fn named(mode: PgSslMode) -> Option<String> {
    Some(format!("{mode:?}"))
}

#[test]
fn a_server_on_this_machine_needs_no_encryption() {
    for url in [
        "postgres://u:p@127.0.0.1/db",
        "postgresql://u:p@127.8.9.10:5433/db",
        "postgres://u:p@[::1]/db",
        "postgres://u:p@localhost/db",
        "postgres://u:p@LocalHost/db",
        "postgres://u:p@%2Ftmp%2Fpg/db",
        "postgres:///db?host=/tmp/pg",
        "postgres://u:p@db.example/db?host=/tmp/pg",
    ] {
        assert_eq!(mode(url, false), named(PgSslMode::Prefer), "{url}");
    }
    let plain = "postgres://u:p@127.0.0.1/db?sslmode=disable";
    assert_eq!(mode(plain, false), named(PgSslMode::Disable));
}

#[test]
fn a_server_elsewhere_is_reached_encrypted() {
    let base = "postgres://u:p@db.example/db";
    let with = |mode: &str| format!("{base}?sslmode={mode}");

    assert_eq!(mode(base, false), named(PgSslMode::VerifyFull));
    assert_eq!(mode(&with("require"), false), named(PgSslMode::Require));
    assert_eq!(mode(&with("verify-ca"), false), named(PgSslMode::VerifyCa));
    for weak in ["disable", "allow", "prefer", "Disable"] {
        assert_eq!(mode(&with(weak), false), None, "{weak}");
    }
    let last = format!("{}&sslmode=disable", with("require"));
    assert_eq!(mode(&last, false), None);
    for elsewhere in [
        "127.0.0.1.example",
        "127.1",
        "[::2]",
        "10.0.0.1",
        "localhost.",
    ] {
        let url = format!("postgres://u:p@{elsewhere}/db");
        assert_eq!(mode(&url, false), named(PgSslMode::VerifyFull), "{url}");
    }
}

#[test]
fn plaintext_elsewhere_needs_the_permission_and_the_setting() {
    let base = "postgres://u:p@db.example/db";

    assert_eq!(mode(base, true), named(PgSslMode::VerifyFull));
    let plain = format!("{base}?sslmode=disable");
    assert_eq!(mode(&plain, true), named(PgSslMode::Disable));
}

/// The mode, or the refusal, when a root certificate is given by the
/// address (`by_address`) or by PGSSLROOTCERT.
fn rooted(host: &str, asked: Option<&str>, allow: bool, by_address: bool) -> String {
    let file = file_holding(PEM.as_bytes());
    let path = file.path().to_str().unwrap();
    let mut url = url::Url::parse(&format!("postgres://u:p@{host}/db")).unwrap();
    if by_address {
        url.query_pairs_mut().append_pair("sslrootcert", path);
    }
    if let Some(asked) = asked {
        url.query_pairs_mut().append_pair("sslmode", asked);
    }
    let in_environment = (!by_address).then(|| OsString::from(path));
    match read(url.as_str(), allow, in_environment) {
        Ok(target) => format!("{:?}", target.0.get_ssl_mode()),
        Err(error) => error.to_string(),
    }
}

#[test]
fn a_root_certificate_is_never_left_unused() {
    let refusal = TargetError::UncheckedRootCert.to_string();
    for host in ["127.0.0.1", "db.example"] {
        for by_address in [true, false] {
            for allow in [false, true] {
                let mode = |asked| rooted(host, asked, allow, by_address);
                let case = format!("{host} {by_address} {allow}");
                assert_eq!(mode(None), "VerifyFull", "{case}");
                assert_eq!(mode(Some("require")), "VerifyFull", "{case}");
                assert_eq!(mode(Some("verify-ca")), "VerifyCa", "{case}");
                assert_eq!(mode(Some("verify-full")), "VerifyFull", "{case}");
                for weak in ["disable", "allow", "prefer"] {
                    assert_eq!(mode(Some(weak)), refusal, "{case} {weak}");
                }
            }
        }
    }
}

/// There is no TLS on a socket, so PGSSLROOTCERT, set for other servers,
/// changes nothing there.
#[test]
fn a_socket_ignores_the_root_certificate_of_the_environment() {
    let good = file_holding(PEM.as_bytes());
    let environments = [
        good.path().as_os_str().to_owned(),
        "/absent".into(),
        "".into(),
        OsString::from_vec(vec![0xff]),
    ];
    for root in environments {
        for url in [
            "postgres://u:p@%2Ftmp%2Fpg/db",
            "postgres:///db?host=/tmp/pg",
        ] {
            let used = |asked: &str| {
                let joint = if url.contains('?') { "&" } else { "?" };
                let url = format!("{url}{joint}{asked}");
                let target = read(&url, false, Some(root.clone())).unwrap();
                format!("{:?}", target.0.get_ssl_mode())
            };
            assert_eq!(used(""), "Prefer", "{url}");
            assert_eq!(used("sslmode=disable"), "Disable", "{url}");
            assert_eq!(used("sslmode=require"), "Require", "{url}");
        }
    }
}

#[test]
fn a_root_certificate_in_a_socket_address_is_refused() {
    let good = file_holding(PEM.as_bytes());
    let path = good.path().to_str().unwrap();
    for url in [
        format!("postgres://u:p@%2Ftmp%2Fpg/db?sslrootcert={path}"),
        format!("postgres:///db?sslrootcert={path}&host=/tmp/pg"),
    ] {
        let error = parse(&url, false).unwrap_err();
        assert!(matches!(error, TargetError::RootCertOnSocket), "{error}");
    }
}

#[test]
fn the_refusal_of_plaintext_recommends_verify_full_only() {
    let text = TargetError::Plaintext.to_string();

    assert!(text.contains("sslmode verify-full;"), "{text}");
    assert!(
        !text.contains("require") && !text.contains("verify-ca"),
        "{text}"
    );
}

#[test]
fn a_certificate_is_a_file_that_can_be_read() {
    let directory = tempfile::TempDir::new().unwrap();
    let inline = "-----BEGIN%20CERTIFICATE-----%0AAA%0A-----END%20CERTIFICATE-----";
    for name in ["sslrootcert", "sslcert", "sslkey"] {
        for value in [directory.path().to_str().unwrap(), "/absent", inline] {
            let url = format!("postgres://127.0.0.1/db?{name}={value}");
            let error = parse(&url, false).unwrap_err();
            assert!(matches!(error, TargetError::CertificateFile(found) if found == name));
        }
    }
}

/// Files sqlx takes no certificate from, or fails on.
const NO_CERTIFICATE: [&[u8]; 4] = [
    b"",
    b"\x30\x82\x01\x0a\x02\x82",
    b"-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n",
    b"-----BEGIN CERTIFICATE-----\nAAAA\n",
];

#[test]
fn a_certificate_file_holds_a_certificate() {
    for data in NO_CERTIFICATE {
        let file = file_holding(data);
        let path = file.path().to_str().unwrap();
        let base = "postgres://u:p@db.example/db";
        let by_address = |name| parse(&format!("{base}?{name}={path}"), false);
        let results = [
            ("sslrootcert", by_address("sslrootcert")),
            ("sslcert", by_address("sslcert")),
            ("PGSSLROOTCERT", read(base, false, Some(path.into()))),
        ];
        for (name, result) in results {
            let error = result.unwrap_err();
            assert!(
                matches!(error, TargetError::NoCertificate(found) if found == name),
                "{name} {data:?}: {error}"
            );
            let text = format!("{error} {error:?}");
            assert!(text.contains(name) && !text.contains(path), "{text}");
        }
    }
}

#[test]
fn the_root_certificate_of_the_environment_is_read_as_sqlx_reads_it() {
    let base = "postgres://u:p@db.example/db";
    let with = |value: OsString| read(base, false, Some(value));

    assert!(with(PEM.into()).is_ok());
    let key = "-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----";
    assert!(matches!(
        with(key.into()),
        Err(TargetError::NoCertificate("PGSSLROOTCERT"))
    ));
    for absent in ["", "/absent"] {
        assert!(matches!(
            with(absent.into()),
            Err(TargetError::CertificateFile("PGSSLROOTCERT"))
        ));
    }
    let not_text = OsString::from_vec(vec![b'/', 0xff]);
    assert!(matches!(
        with(not_text.clone()),
        Err(TargetError::RootCertNotText)
    ));
    // The address's own certificate is the one used.
    let good = file_holding(PEM.as_bytes());
    let url = format!("{base}?sslrootcert={}", good.path().display());
    assert!(read(&url, false, Some(not_text)).is_ok());
}

#[test]
fn the_supported_settings_are_accepted() {
    let url = "postgres://u:p@127.0.0.1/db?application_name=a&options[search_path]=s";

    let target = parse(url, false).unwrap();

    assert_eq!(target.0.get_application_name(), Some("a"));
    assert!(
        target
            .0
            .get_options()
            .unwrap()
            .ends_with("-c search_path=s")
    );
    assert_eq!(format!("{target:?}"), "PgTarget(..)");
}

#[test]
fn an_unknown_setting_is_refused_without_showing_the_address() {
    for url in [
        "postgres://u:hunter2@h/db?pasword=hunter3",
        "postgres://u:hunter2@h:port/db",
        "mysql://u:hunter2@h/db",
        "hunter2",
        "postgres://u:hunter2@h/db?hunter3",
        "postgres://u:hunter2@h/db?sslmode=hunter3",
        "postgres://u:hunter2@h/db?host=hunter3",
        "postgres://u:hunter2@h/db?hostaddr=hunter3",
        "postgres://u:hunter2@h/db?options[hunter3]=1",
        "postgres://u:hunter2@h/db?sslrootcert=/hunter3/absent",
        "postgres://u:%ff@h/db",
        "postgres://u:hunter2@/db",
    ] {
        let error = parse(url, false).unwrap_err();
        let text = format!("{error} {error:?}");
        assert!(!text.contains("hunter") && !text.contains("u:"), "{text}");
    }
}

#[test]
fn a_refusal_says_what_is_wrong() {
    let said = |url: &str| parse(url, false).unwrap_err().to_string();

    assert!(said("postgres://h/db?hostaddr=10.0.0.1").contains("hostaddr"));
    assert!(said("postgres://h/db?host=other").contains("socket path"));
    assert!(said("postgres:///db").contains("no host"));
    assert!(said("postgres:db").contains("no host"));
    assert!(said("postgres://h/db?sslrootcert=/absent").contains("sslrootcert"));
    assert!(said("postgres://h/db?sslmode=disable").contains("TORII_DATABASE_ALLOW_PLAINTEXT"));
}

const CHILD_MARKER: &str = "TORII_TARGET_TEST_CHILD";
const ROOT_CHILD_MARKER: &str = "TORII_TARGET_TEST_ROOT_CHILD";

// Env vars are process-global, so they are set for a child process. Only the
// children use `PgTarget::parse`, which reads them.
#[test]
fn the_variables_of_sqlx_change_neither_the_host_nor_the_encryption() {
    let parsed = |url: &str| {
        let target = PgTarget::parse(url, false).ok()?;
        Some(format!("{:?}", target.0.get_ssl_mode()))
    };
    if std::env::var_os(CHILD_MARKER).is_some() {
        let url = "postgres://u@db.example/db";
        let target = PgTarget::parse(url, false).unwrap();
        assert_eq!(target.0.get_host(), "db.example");
        assert_eq!(parsed(url), named(PgSslMode::VerifyFull));
        assert_eq!(parsed("postgres:///db"), None);
        return;
    }
    if std::env::var_os(ROOT_CHILD_MARKER).is_some() {
        let required = "postgres://u@db.example/db?sslmode=require";
        assert_eq!(parsed(required), named(PgSslMode::VerifyFull));
        return;
    }
    let name = "the_variables_of_sqlx_change_neither_the_host_nor_the_encryption";
    for (marker, root) in [(CHILD_MARKER, None), (ROOT_CHILD_MARKER, Some(PEM))] {
        let mut child = Command::new(std::env::current_exe().unwrap());
        child
            .args([
                "--exact",
                &format!("store::postgres::target::tests::{name}"),
            ])
            .env(marker, "1")
            .env("PGHOST", "elsewhere.example")
            .env("PGSSLMODE", "disable")
            .env_remove("PGHOSTADDR")
            .env_remove("PGSSLROOTCERT");
        child.envs(root.map(|pem| ("PGSSLROOTCERT", pem)));
        let output = child.output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{stdout}");
        assert!(stdout.contains("1 passed"), "{stdout}");
    }
}
