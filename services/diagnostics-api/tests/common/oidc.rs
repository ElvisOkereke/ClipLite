//! GitHub Actions OIDC stand-ins: locally generated RSA keys, a fake JWKS source and minted
//! tokens. Nothing here talks to GitHub.
#![allow(dead_code)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use cliplite_diagnostics_api::oidc::{JwksSource, OidcPolicy, OidcVerifier};
use jsonwebtoken::jwk::JwkSet;
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use rsa::pkcs1::EncodeRsaPrivateKey;
use rsa::traits::PublicKeyParts;
use serde_json::{json, Value};

pub const AUD: &str = "https://diag.example.com";
pub const REPO_ID: &str = "1226809013";
pub const WORKFLOW_REF: &str = "ElvisOkereke/ClipLite/.github/workflows/agent.yml@refs/heads/main";
pub const ISSUER: &str = "https://token.actions.githubusercontent.com";

pub struct TestKey {
    pub kid: String,
    pub der: Vec<u8>,
    pub n: String,
    pub e: String,
}

fn generate(kid: &str) -> TestKey {
    let key = rsa::RsaPrivateKey::new(&mut rand::thread_rng(), 2048).expect("rsa key");
    TestKey {
        kid: kid.to_string(),
        der: key.to_pkcs1_der().expect("pkcs1").as_bytes().to_vec(),
        n: URL_SAFE_NO_PAD.encode(key.n().to_bytes_be()),
        e: URL_SAFE_NO_PAD.encode(key.e().to_bytes_be()),
    }
}

/// The key GitHub "currently" signs with.
pub fn key1() -> &'static TestKey {
    static K: OnceLock<TestKey> = OnceLock::new();
    K.get_or_init(|| generate("kid-one"))
}

/// A second key (rotation, or an attacker's key).
pub fn key2() -> &'static TestKey {
    static K: OnceLock<TestKey> = OnceLock::new();
    K.get_or_init(|| generate("kid-two"))
}

pub fn jwk_json(k: &TestKey) -> Value {
    json!({ "kty": "RSA", "kid": k.kid, "alg": "RS256", "use": "sig", "n": k.n, "e": k.e })
}

pub fn jwks(keys: &[&TestKey]) -> JwkSet {
    let keys: Vec<Value> = keys.iter().map(|k| jwk_json(k)).collect();
    serde_json::from_value(json!({ "keys": keys })).expect("jwks")
}

/// A JWKS source that serves whatever `set` holds and counts fetches.
pub struct FakeJwks {
    pub set: Mutex<JwkSet>,
    pub calls: AtomicUsize,
}

impl FakeJwks {
    pub fn new(set: JwkSet) -> Arc<Self> {
        Arc::new(FakeJwks { set: Mutex::new(set), calls: AtomicUsize::new(0) })
    }
    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl JwksSource for FakeJwks {
    async fn fetch(&self) -> anyhow::Result<JwkSet> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(self.set.lock().unwrap().clone())
    }
}

pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64
}

/// Claims of a genuine agent-job token for GitHub run `run_id`.
pub fn claims(run_id: i64) -> Value {
    let now = now();
    json!({
        "iss": ISSUER,
        "aud": AUD,
        "sub": "repo:ElvisOkereke/ClipLite:environment:agent",
        "iat": now - 5,
        "nbf": now - 5,
        "exp": now + 300,
        "repository": "ElvisOkereke/ClipLite",
        "repository_id": REPO_ID,
        "repository_owner_id": "57872669",
        "job_workflow_ref": WORKFLOW_REF,
        "workflow_ref": WORKFLOW_REF,
        "environment": "agent",
        "run_id": run_id.to_string(),
        "run_attempt": "1",
        "event_name": "issues",
        "ref": "refs/heads/main",
    })
}

/// An RS256 token signed by `key`, with `key`'s kid.
pub fn mint(key: &TestKey, claims: &Value) -> String {
    mint_with_kid(key, &key.kid, claims)
}

pub fn mint_with_kid(key: &TestKey, kid: &str, claims: &Value) -> String {
    let mut h = Header::new(Algorithm::RS256);
    h.kid = Some(kid.to_string());
    jsonwebtoken::encode(&h, claims, &EncodingKey::from_rsa_der(&key.der)).expect("sign")
}

/// The verifier the server would build for the default repository, over `source`.
pub fn policy() -> OidcPolicy {
    OidcPolicy::new(AUD, REPO_ID, "ElvisOkereke/ClipLite")
}

pub fn verifier(source: Arc<FakeJwks>) -> OidcVerifier {
    OidcVerifier::new(source, policy())
}
