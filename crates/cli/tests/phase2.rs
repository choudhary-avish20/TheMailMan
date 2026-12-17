use std::{
    fs,
    io::Write,
    process::{Command, Stdio},
};

#[test]
fn custom_registration_and_sender_guard() {
    let db = std::env::temp_dir().join(format!(
        "mailman-custom-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let cli = env!("CARGO_BIN_EXE_mailman-cli");
    for (host, port, ok) in [
        ("-bad.test", "587", false),
        ("imap.example.test", "25", false),
        ("imap.example.test", "587", true),
    ] {
        let output = Command::new(cli)
            .arg("add-account")
            .arg(&db)
            .args(["custom", "me@example.test", host, "smtp.example.test", port])
            .output()
            .unwrap();
        assert_eq!(output.status.success(), ok);
        assert_eq!(db.exists(), ok);
    }
    let mut child = Command::new(cli)
        .arg("send")
        .arg(&db)
        .args([
            "--from",
            "other@example.test",
            "--to",
            "test@example.test",
            "--subject",
            "Test",
        ])
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"test").unwrap();
    let output = child.wait_with_output().unwrap();
    fs::remove_file(&db).unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("From address must match"));
}

#[test]
fn smtp_transport() {
    assert!(
        Command::new("python3")
            .args(["-B", "../sync-core/src/test_submit.py"])
            .status()
            .unwrap()
            .success()
    );
}
