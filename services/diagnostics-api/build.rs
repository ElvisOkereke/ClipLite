//! DB tests (`#[sqlx::test]`) need a Postgres server: they compile only when
//! `DATABASE_URL` is set at build time (CI provides one), otherwise they are skipped.
fn main() {
    println!("cargo:rustc-check-cfg=cfg(has_db)");
    println!("cargo:rerun-if-env-changed=DATABASE_URL");
    if std::env::var_os("DATABASE_URL").is_some_and(|v| !v.is_empty()) {
        println!("cargo:rustc-cfg=has_db");
    } else {
        println!("cargo:warning=DATABASE_URL is unset: the #[sqlx::test] DB tests are skipped");
    }
}
