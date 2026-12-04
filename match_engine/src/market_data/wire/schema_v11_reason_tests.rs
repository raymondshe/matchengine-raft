use super::*;

#[test]
fn new_reason_codes_round_trip() {
    for (reason, code) in [
        (RejectReason::SelfTradePrevented, 9),
        (RejectReason::PegWouldCross, 10),
        (RejectReason::PegReferenceUnavailable, 11),
    ] {
        assert_eq!(code, reason_code(Some(reason)));
        assert_eq!(Some(reason), decode_reason(code).unwrap());
    }
}
