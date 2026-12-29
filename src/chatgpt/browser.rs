//! Signing in with a browser on the operator's machine: the address it opens,
//! and the address the issuer sends it back to.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reqwest::Url;
use sha2::{Digest, Sha256};

use super::issuer::join;

const SCOPE: &str = "openid profile email offline_access";

/// A sign-in the browser has not come back from. No `Debug`: the verifier is a
/// secret, and stays in the gateway.
pub struct Browser {
    pub state: String,
    pub verifier: String,
    pub redirect_uri: String,
}

impl Browser {
    /// `port` is where the operator's machine waits for the browser.
    pub fn new(port: u16) -> Browser {
        Browser {
            state: random(),
            verifier: random(),
            redirect_uri: format!("http://localhost:{port}/auth/callback"),
        }
    }

    /// Where the operator approves the sign-in.
    pub fn url(&self, issuer: &Url, client_id: &str) -> String {
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(self.verifier.as_bytes()));
        let query = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs([
                ("response_type", "code"),
                ("client_id", client_id),
                ("redirect_uri", &self.redirect_uri),
                ("scope", SCOPE),
                ("code_challenge", &challenge),
                ("code_challenge_method", "S256"),
                ("state", &self.state),
                ("id_token_add_organizations", "true"),
                ("codex_cli_simplified_flow", "true"),
                ("originator", "torii"),
            ])
            .finish();
        format!("{}?{query}", join(issuer, "/oauth/authorize"))
    }
}

/// 256 random bits.
fn random() -> String {
    URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>())
}
