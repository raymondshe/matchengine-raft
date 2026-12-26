use std::{path::Path, process::Command};

#[test]
fn platform_business_flows() {
    let suite = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let status = Command::new("python3")
        .arg("-B")
        .args(["-m", "unittest", "discover", "-v", "-s"])
        .arg(suite)
        .env(
            "EXCHANGE_TEST_SERVER",
            env!("CARGO_BIN_EXE_exchange-server"),
        )
        .status()
        .expect("集成测试需要 Python 3");
    assert!(status.success(), "平台 HTTP 业务联调失败");
}
