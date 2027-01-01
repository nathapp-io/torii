use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

use super::*;

fn jwt(claims: &str) -> String {
    format!("e30.{}.sig", URL_SAFE_NO_PAD.encode(claims))
}

#[test]
fn exp_claim_wins_over_expires_in() {
    let token = jwt(r#"{"exp": 5000}"#);

    assert_eq!(expires_at(&token, Some(60), 1000), 5000);
}

#[test]
fn without_exp_expires_in_counts_from_now() {
    let token = jwt(r#"{}"#);

    assert_eq!(expires_at(&token, Some(60), 1000), 1060);
}

#[test]
fn without_either_it_is_an_hour_from_now() {
    assert_eq!(expires_at(&jwt("{}"), None, 1000), 4600);
    assert_eq!(expires_at("not a jwt", None, 1000), 4600);
}

#[test]
fn the_account_is_read_from_the_auth_claim() {
    let token = jwt(r#"{"https://api.openai.com/auth":{"chatgpt_account_id":"acct-1"}}"#);

    assert_eq!(account_id(&token).as_deref(), Some("acct-1"));
    assert_eq!(account_id(&jwt("{}")), None);
}

#[test]
fn the_json_form_reads_back_the_same() {
    let tokens = ChatGptTokens {
        access_token: "a".into(),
        refresh_token: "r".into(),
        account_id: "acct".into(),
        expires_at: 1234,
        obtained_at: 1200,
    };

    let back = ChatGptTokens::from_json(&tokens.to_json()).unwrap();

    assert_eq!(back.access_token, "a");
    assert_eq!(back.refresh_token, "r");
    assert_eq!(back.account_id, "acct");
    assert_eq!(back.expires_at, 1234);
    assert_eq!(back.obtained_at, 1200);
}

#[test]
fn the_tokens_are_wiped() {
    fn wiped_when_dropped<T: ZeroizeOnDrop>(_: &T) {}
    let mut tokens = ChatGptTokens {
        access_token: "a".into(),
        refresh_token: "r".into(),
        account_id: "acct".into(),
        expires_at: 1234,
        obtained_at: 1200,
    };
    wiped_when_dropped(&tokens);
    wiped_when_dropped(&tokens.to_json());

    tokens.zeroize();

    assert_eq!(tokens.access_token, "");
    assert_eq!(tokens.refresh_token, "");
    assert_eq!(tokens.account_id, "");
}
