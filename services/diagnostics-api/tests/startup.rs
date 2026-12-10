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
    for k in ["DATABASE_URL", "S3_ENDPOINT", "S3_BUCKET", "GITHUB_CLIENT_SECRET", "PUBLIC_BASE_URL"] {
        assert!(err.contains(k), "{err}");
    }
    assert!(!err.contains("SESSION_KEY"), "{err}");
}

#[test]
fn startup_fails_when_the_external_reaper_has_no_good_token() {
    for token in [None, Some("short")] {
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_cliplite-diagnostics-api"));
        cmd.env_clear()
            .env("DATABASE_URL", "postgres://u:p@127.0.0.1:1/db")
            .env("S3_ENDPOINT", "http://127.0.0.1:9")
            .env("S3_BUCKET", "b")
            .env("S3_ACCESS_KEY_ID", "a")
            .env("S3_SECRET_ACCESS_KEY", "s")
            .env("PUBLIC_BASE_URL", "http://localhost:8080")
            .env("SESSION_KEY", "k".repeat(64))
            .env("GITHUB_CLIENT_ID", "id")
            .env("GITHUB_CLIENT_SECRET", "secret")
            .env("REAPER_MODE", "external");
        if let Some(t) = token {
            cmd.env("REAPER_TOKEN", t);
        }
        let out = cmd.output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{token:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains("REAPER_TOKEN"), "{err}");
        assert!(!err.contains("short"), "the token is never echoed: {err}");
    }
}
