//! GitHub Actions OIDC verification against a fake JWKS and locally generated keys.
mod common;

use std::sync::Arc;
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use cliplite_diagnostics_api::oidc::{OidcError, OidcVerifier};
use common::oidc::*;
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use serde_json::{json, Value};

fn fake() -> Arc<FakeJwks> {
    FakeJwks::new(jwks(&[key1()]))
}

async fn check(claims: &Value) -> Result<i64, OidcError> {
    run(&verifier(fake()), &mint(key1(), claims)).await
}

/// The run id a token verifies to.
async fn run(v: &OidcVerifier, token: &str) -> Result<i64, OidcError> {
    v.verify(token).await.map(|r| r.run_id)
}

fn with(mut c: Value, k: &str, v: Value) -> Value {
    c[k] = v;
    c
}

fn without(mut c: Value, k: &str) -> Value {
    c.as_object_mut().unwrap().remove(k);
    c
}

#[tokio::test]
async fn a_genuine_agent_job_token_verifies_to_its_run_id() {
    assert_eq!(check(&claims(4242)).await, Ok(4242));
}

#[tokio::test]
async fn a_wrong_repository_is_rejected() {
    for bad in [json!("1226809014"), json!(""), json!(1226809013)] {
        let r = check(&with(claims(1), "repository_id", bad.clone())).await;
        assert!(r.is_err(), "{bad}");
    }
    assert!(check(&without(claims(1), "repository_id")).await.is_err());
}

#[tokio::test]
async fn a_wrong_workflow_ref_is_rejected() {
    for bad in [
        "ElvisOkereke/ClipLite/.github/workflows/agent.yml@refs/heads/feature",
        "ElvisOkereke/ClipLite/.github/workflows/agent.yml@refs/heads/main-evil",
        "ElvisOkereke/ClipLite/.github/workflows/agent.yml@refs/pull/1/merge",
        "ElvisOkereke/ClipLite/.github/workflows/ci.yml@refs/heads/main",
        "attacker/ClipLite/.github/workflows/agent.yml@refs/heads/main",
        "elvisokereke/cliplite/.github/workflows/agent.yml@refs/heads/main",
        "",
    ] {
        let r = check(&with(claims(1), "job_workflow_ref", json!(bad))).await;
        assert!(matches!(r, Err(OidcError::Claims(_))), "{bad}: {r:?}");
    }
    assert!(check(&without(claims(1), "job_workflow_ref")).await.is_err());
}

#[tokio::test]
async fn a_wrong_environment_is_rejected() {
    for bad in [json!("production"), json!("Agent"), json!(""), json!(null)] {
        let r = check(&with(claims(1), "environment", bad.clone())).await;
        assert!(r.is_err(), "{bad}");
    }
    assert!(check(&without(claims(1), "environment")).await.is_err());
}

#[tokio::test]
async fn a_missing_or_malformed_run_id_is_rejected() {
    for bad in [json!("12x"), json!(""), json!("-5"), json!(null)] {
        let r = check(&with(claims(1), "run_id", bad.clone())).await;
        assert!(r.is_err(), "{bad}");
    }
    assert!(check(&without(claims(1), "run_id")).await.is_err());
}

#[tokio::test]
async fn the_run_attempt_is_returned_and_must_be_well_formed() {
    let v = verifier(fake());
    let id = v.verify(&mint(key1(), &with(claims(7), "run_attempt", json!("3")))).await.unwrap();
    assert_eq!((id.run_id, id.run_attempt), (7, 3));
    for bad in [json!("0"), json!("x"), json!(""), json!(2), json!(null)] {
        let r = check(&with(claims(1), "run_attempt", bad.clone())).await;
        assert!(r.is_err(), "{bad}");
    }
    assert!(check(&without(claims(1), "run_attempt")).await.is_err());
}

#[tokio::test]
async fn a_failed_refresh_backs_off_and_the_stale_set_serves() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    struct Flaky {
        down: AtomicBool,
        calls: AtomicUsize,
    }
    #[async_trait::async_trait]
    impl cliplite_diagnostics_api::oidc::JwksSource for Flaky {
        async fn fetch(&self) -> anyhow::Result<jsonwebtoken::jwk::JwkSet> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.down.load(Ordering::SeqCst) {
                anyhow::bail!("down")
            }
            Ok(jwks(&[key1()]))
        }
    }
    let src = Arc::new(Flaky { down: AtomicBool::new(false), calls: AtomicUsize::new(0) });
    // TTL zero: every request finds the set stale.
    let v = OidcVerifier::with_ttl(src.clone(), policy(), Duration::ZERO);
    assert_eq!(run(&v, &mint(key1(), &claims(1))).await, Ok(1));
    src.down.store(true, Ordering::SeqCst);
    assert_eq!(run(&v, &mint(key1(), &claims(2))).await, Ok(2), "stale set serves");
    assert_eq!(run(&v, &mint(key1(), &claims(3))).await, Ok(3));
    assert_eq!(src.calls.load(Ordering::SeqCst), 2, "no retry right after a failure");
}

#[tokio::test]
async fn expiry_and_not_before_have_sixty_seconds_of_leeway() {
    let n = now();
    let r = check(&with(claims(1), "exp", json!(n - 120))).await;
    assert_eq!(r, Err(OidcError::Expired), "expired two minutes ago");
    assert_eq!(check(&with(claims(1), "exp", json!(n - 30))).await, Ok(1), "inside the leeway");
    let r = check(&with(claims(1), "nbf", json!(n + 120))).await;
    assert_eq!(r, Err(OidcError::Expired), "not yet valid");
    assert_eq!(check(&with(claims(1), "nbf", json!(n + 30))).await, Ok(1));
    assert!(check(&without(claims(1), "exp")).await.is_err(), "exp is required");
}

#[tokio::test]
async fn a_wrong_issuer_or_audience_is_rejected() {
    for (k, bad) in [
        ("iss", json!("https://token.actions.githubusercontent.com.evil.example")),
        ("iss", json!("https://evil.example")),
        ("aud", json!("https://other.example.com")),
        ("aud", json!(["https://other.example.com"])),
        ("aud", json!("https://diag.example.com.evil")),
    ] {
        let r = check(&with(claims(1), k, bad.clone())).await;
        assert!(r.is_err(), "{k}={bad}");
    }
    assert!(check(&without(claims(1), "aud")).await.is_err());
    assert!(check(&without(claims(1), "iss")).await.is_err());
    // The audience with a trailing slash (as `PUBLIC_BASE_URL` may be written) also matches.
    assert_eq!(check(&with(claims(1), "aud", json!("https://diag.example.com/"))).await, Ok(1));
}

#[tokio::test]
async fn a_bad_signature_is_rejected() {
    // Signed by another key but claiming the trusted key's kid.
    let forged = mint_with_kid(key2(), &key1().kid, &claims(1));
    assert_eq!(run(&verifier(fake()), &forged).await, Err(OidcError::Signature));
    // A genuine token whose payload was swapped afterwards.
    let good = mint(key1(), &claims(1));
    let parts: Vec<&str> = good.split('.').collect();
    let other = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims(999)).unwrap());
    let tampered = format!("{}.{}.{}", parts[0], other, parts[2]);
    assert_eq!(run(&verifier(fake()), &tampered).await, Err(OidcError::Signature));
}

#[tokio::test]
async fn alg_none_and_hs256_are_rejected() {
    let body = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims(1)).unwrap());
    for header in [
        json!({"alg": "none", "typ": "JWT"}),
        json!({"alg": "none", "kid": key1().kid}),
        json!({"alg": "None", "kid": key1().kid}),
    ] {
        let h = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&header).unwrap());
        for token in [format!("{h}.{body}."), format!("{h}.{body}")] {
            assert!(run(&verifier(fake()), &token).await.is_err(), "{header}");
        }
    }
    // HS256 keyed with the public modulus (the classic key-confusion attack).
    let mut h = Header::new(Algorithm::HS256);
    h.kid = Some(key1().kid.clone());
    for secret in [key1().n.as_bytes(), b"secret".as_slice()] {
        let t = jsonwebtoken::encode(&h, &claims(1), &EncodingKey::from_secret(secret)).unwrap();
        assert_eq!(run(&verifier(fake()), &t).await, Err(OidcError::Algorithm));
    }
}

#[tokio::test]
async fn garbage_is_rejected() {
    let v = verifier(fake());
    for t in ["", "a", "a.b", "a.b.c", "....", &"x".repeat(20_000)] {
        assert!(run(&v, t).await.is_err(), "{t:.20}");
    }
}

#[tokio::test]
async fn the_jwks_is_cached_and_refetched_once_for_an_unknown_kid() {
    let source = fake();
    let v = verifier(source.clone());
    assert_eq!(run(&v, &mint(key1(), &claims(1))).await, Ok(1));
    assert_eq!(run(&v, &mint(key1(), &claims(2))).await, Ok(2));
    assert_eq!(source.calls(), 1, "cached");
    // GitHub rotates: the new key is unknown to the cache, so one refetch finds it.
    *source.set.lock().unwrap() = jwks(&[key1(), key2()]);
    assert_eq!(run(&v, &mint(key2(), &claims(3))).await, Ok(3));
    assert_eq!(source.calls(), 2);
    // An unknown kid right after a refetch does not hammer the source.
    let r = run(&v, &mint_with_kid(key2(), "kid-unknown", &claims(4))).await;
    assert_eq!(r, Err(OidcError::UnknownKey));
    let r = run(&v, &mint_with_kid(key2(), "kid-unknown-2", &claims(4))).await;
    assert_eq!(r, Err(OidcError::UnknownKey));
    assert_eq!(source.calls(), 2, "at most one refetch per interval");
    // A token without a kid is rejected without a fetch.
    let mut h = Header::new(Algorithm::RS256);
    h.kid = None;
    let t = jsonwebtoken::encode(&h, &claims(5), &EncodingKey::from_rsa_der(&key1().der)).unwrap();
    assert_eq!(run(&v, &t).await, Err(OidcError::UnknownKey));
    assert_eq!(source.calls(), 2);
}

#[tokio::test]
async fn the_cache_expires() {
    let source = fake();
    let v = OidcVerifier::with_ttl(source.clone(), policy(), Duration::ZERO);
    assert_eq!(run(&v, &mint(key1(), &claims(1))).await, Ok(1));
    assert_eq!(run(&v, &mint(key1(), &claims(1))).await, Ok(1));
    assert_eq!(source.calls(), 2);
}

#[tokio::test]
async fn non_rsa_keys_in_the_jwks_are_never_used() {
    // An `oct` key with the trusted kid: must not turn into an HMAC secret.
    let set = serde_json::from_value(json!({ "keys": [
        { "kty": "oct", "kid": key1().kid, "k": URL_SAFE_NO_PAD.encode(b"secret") }
    ]}))
    .unwrap();
    let v = verifier(FakeJwks::new(set));
    let mut h = Header::new(Algorithm::HS256);
    h.kid = Some(key1().kid.clone());
    let t = jsonwebtoken::encode(&h, &claims(1), &EncodingKey::from_secret(b"secret")).unwrap();
    assert!(run(&v, &t).await.is_err());
    assert!(run(&v, &mint(key1(), &claims(1))).await.is_err());
}

#[test]
fn the_policy_uses_the_configured_repository() {
    let p = cliplite_diagnostics_api::oidc::OidcPolicy::new("https://a.example/", "42", "octo/repo");
    assert_eq!(p.job_workflow_ref, "octo/repo/.github/workflows/agent.yml@refs/heads/main");
    assert_eq!(p.repository_id, "42");
    assert_eq!(p.environment, "agent");
    assert!(p.audiences.contains(&"https://a.example".to_string()));
    assert!(p.audiences.contains(&"https://a.example/".to_string()));
}
