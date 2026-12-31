use super::*;
use crate::store::Cause;

#[test]
fn an_unusable_database_refuses_and_any_other_failure_is_the_gateways() {
    let unavailable = Refusal::from(StoreError::Unavailable(Cause::TimedOut));
    let failed = Refusal::from(StoreError::Poisoned);

    assert_eq!(unavailable.kind, GatewayErrorKind::StoreUnavailable);
    assert_eq!(unavailable.message, UNAVAILABLE_MESSAGE);
    assert_eq!(failed.kind, GatewayErrorKind::Internal);
}
