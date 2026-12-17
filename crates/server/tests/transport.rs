use std::process::Command;

#[test]
fn https_mailbox_and_device_lifecycle() {
    let status = Command::new("python3")
        .args([
            "-I",
            "-B",
            "tests/https.py",
            env!("CARGO_BIN_EXE_mailman-server"),
        ])
        .status()
        .expect("Python 3 is required for HTTPS tests");
    assert!(status.success());
}
