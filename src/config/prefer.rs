//! Which account of a provider a new conversation goes to.

use super::AuthStyle;

/// Whether the emptiest account is preferred to the first in the order set.
/// That needs the accounts' own limits, which torii learns from `quota_path`
/// or from the replies to a ChatGPT sign-in.
pub(super) fn emptiest(
    raw: Option<&str>,
    auth: &AuthStyle,
    quota_path: Option<&str>,
) -> Result<bool, &'static str> {
    match raw {
        None | Some("order") => Ok(false),
        Some("emptiest") if quota_path.is_some() || *auth == AuthStyle::ChatGpt => Ok(true),
        Some("emptiest") => {
            Err("`emptiest` needs `quota_path`, or accounts that sign in to ChatGPT")
        }
        Some(_) => Err("must be `order` or `emptiest`"),
    }
}

#[cfg(test)]
mod tests {
    use super::emptiest;
    use crate::config::AuthStyle;

    #[test]
    fn the_emptiest_needs_a_way_to_know_it() {
        let key = AuthStyle::Bearer;
        assert_eq!(emptiest(None, &key, None), Ok(false));
        assert_eq!(emptiest(Some("order"), &key, Some("usage")), Ok(false));
        assert_eq!(emptiest(Some("emptiest"), &key, Some("usage")), Ok(true));
        assert_eq!(
            emptiest(Some("emptiest"), &AuthStyle::ChatGpt, None),
            Ok(true)
        );
        assert!(emptiest(Some("emptiest"), &key, None).is_err());
        assert!(emptiest(Some("emptiest"), &AuthStyle::None, None).is_err());
        for other in ["", "Emptiest", "fullest", "soonest"] {
            assert!(
                emptiest(Some(other), &key, Some("usage")).is_err(),
                "{other}"
            );
        }
    }
}
