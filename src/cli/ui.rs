//! `torii ui`: a one-time link that signs in to the web UI.

use std::net::{Ipv4Addr, SocketAddr};

use super::CliError;
use crate::admin::UiCode;
use crate::admin::client::Client;

pub(super) async fn run(client: &Client) -> Result<(), CliError> {
    let made: UiCode = client.post("/ui/code").await?;
    print!("{}", said(made.address, &made.code));
    Ok(())
}

/// The link, and how to reach it from elsewhere.
fn said(address: SocketAddr, code: &str) -> String {
    // On every address, `[::]` too, the UI is reached on 127.0.0.1.
    let address = if address.ip().is_unspecified() {
        SocketAddr::new(Ipv4Addr::LOCALHOST.into(), address.port())
    } else {
        address
    };
    let port = address.port();
    // ssh must give up when a program over there already listens on the port:
    // the link would hand that program the code. Both ends name the address of
    // the link, since ssh also listens on ::1 when it is left unsaid, and is
    // content with either.
    let forward = match address {
        SocketAddr::V4(v4) => format!("{ip}:{port}:{ip}:{port}", ip = v4.ip()),
        // Quoted, because a shell reads the brackets itself.
        SocketAddr::V6(v6) => format!("'[{ip}]:{port}:[{ip}]:{port}'", ip = v6.ip()),
    };
    // A loopback address that a Mac over there does not have by itself.
    let other = match address {
        SocketAddr::V4(v4) if *v4.ip() != Ipv4Addr::LOCALHOST => Some(*v4.ip()),
        _ => None,
    };
    let mac = other.map_or_else(String::new, |ip| {
        format!("A Mac there needs the address first: sudo ifconfig lo0 alias {ip}\n")
    });
    format!(
        "http://{address}/login?code={code}\n\
         The link works once, within 2 minutes.\n\
         From another machine, run this there first: \
         ssh -o ExitOnForwardFailure=yes -L {forward} <this-host>\n{mac}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Without the option ssh goes on when another program over there already
    /// listens on the port, and the link would hand it the code.
    #[test]
    fn a_wildcard_listener_prints_a_loopback_link_and_forward() {
        for address in ["0.0.0.0:8061", "[::]:8061"] {
            let said = said(address.parse().unwrap(), "x");
            assert!(
                said.starts_with("http://127.0.0.1:8061/login?code=x\n"),
                "{said}"
            );
            assert!(said.contains("-L 127.0.0.1:8061:127.0.0.1:8061"), "{said}");
        }
    }

    #[test]
    fn the_forward_fails_rather_than_leave_the_port_to_another_program() {
        for (address, forward) in [
            ("127.0.0.1:8061", "127.0.0.1:8061:127.0.0.1:8061"),
            ("[::1]:8061", "'[::1]:8061:[::1]:8061'"),
        ] {
            let said = said(address.parse().unwrap(), "x");

            let line = format!("ssh -o ExitOnForwardFailure=yes -L {forward} <this-host>\n");
            assert!(said.ends_with(&line), "{said}");
        }
    }

    /// The link names this address, so the other machine has to listen there.
    #[test]
    fn another_loopback_address_is_forwarded_from_that_address() {
        let said = said("127.0.0.2:8061".parse().unwrap(), "x");

        assert!(said.starts_with("http://127.0.0.2:8061/login?code=x\n"));
        let forward = "-L 127.0.0.2:8061:127.0.0.2:8061 <this-host>\n";
        assert!(said.contains(forward), "{said}");
        let alias = "sudo ifconfig lo0 alias 127.0.0.2";
        assert!(said.contains(alias), "{said}");
    }
}
