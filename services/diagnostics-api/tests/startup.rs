//! The binary refuses to start without its configuration and names what is missing.

#[test]
fn startup_fails_clearly_without_config() {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_cliplite-diagnostics-api"))
        .env_clear()
        .env("SESSION_KEY", "k".repeat(64))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    for k in ["DATABASE_URL", "R2_ENDPOINT", "R2_BUCKET", "GITHUB_CLIENT_SECRET", "PUBLIC_BASE_URL"] {
        assert!(err.contains(k), "{err}");
    }
    assert!(!err.contains("SESSION_KEY"), "{err}");
}
