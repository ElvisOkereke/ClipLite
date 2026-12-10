//! Optional smoke test of the real [`S3Storage`] against an S3-compatible server
//! (`docker-compose.dev.yml`). Runs only when `S3_TEST_ENDPOINT` is set, e.g.
//! `S3_TEST_ENDPOINT=http://localhost:9000 cargo test --test s3_smoke`;
//! credentials from `S3_TEST_ACCESS_KEY` / `S3_TEST_SECRET_KEY` (compose defaults).

use std::time::Duration;

use bytes::Bytes;
use cliplite_diagnostics_api::storage::{S3Storage, Storage};
use rusty_s3::{Bucket, Credentials, S3Action, UrlStyle};

#[tokio::test]
async fn s3_storage_against_a_real_server() {
    let Ok(endpoint) = std::env::var("S3_TEST_ENDPOINT") else {
        eprintln!("S3_TEST_ENDPOINT unset: skipping the S3 smoke test");
        return;
    };
    let key_id = std::env::var("S3_TEST_ACCESS_KEY").unwrap_or_else(|_| "devaccess".into());
    let secret = std::env::var("S3_TEST_SECRET_KEY").unwrap_or_else(|_| "devsecret123".into());
    let bucket_name = format!("smoke-{}", uuid::Uuid::new_v4().simple());
    let endpoint: url::Url = endpoint.parse().unwrap();

    // Create a throwaway bucket.
    let bucket = Bucket::new(endpoint.clone(), UrlStyle::Path, bucket_name.clone(), "auto").unwrap();
    let creds = Credentials::new(&key_id, &secret);
    let http = reqwest::Client::new();
    let resp = http.put(bucket.create_bucket(&creds).sign(Duration::from_secs(60))).send().await.unwrap();
    assert!(resp.status().is_success(), "create bucket: {}", resp.status());

    let s = S3Storage::new(endpoint, &bucket_name, &key_id, &secret).unwrap();
    let body = b"PK fake zip body".to_vec();

    // The presigned PUT accepts exactly the signed length...
    let p = s.presign_put("uploads/i/r.zip", body.len() as u64, Duration::from_secs(600));
    let mut put = http.put(&p.url).body(body.clone());
    for (k, v) in &p.headers {
        put = put.header(k, v);
    }
    let resp = put.send().await.unwrap();
    assert!(resp.status().is_success(), "presigned PUT: {}", resp.status());

    // ...and refuses another length.
    let p2 = s.presign_put("uploads/i/r2.zip", 4, Duration::from_secs(600));
    let resp = http.put(&p2.url).body(body.clone()).send().await.unwrap();
    assert!(!resp.status().is_success(), "a body longer than the signed length was accepted");
    assert!(s.head("uploads/i/r2.zip").await.unwrap().is_none());

    let head = s.head("uploads/i/r.zip").await.unwrap().unwrap();
    assert_eq!(head.size, body.len() as u64);
    assert_eq!(s.get("uploads/i/r.zip", 1024).await.unwrap().unwrap().as_ref(), body.as_slice());
    assert!(s.get("uploads/i/r.zip", 4).await.is_err());
    s.put("reports/i/r.zip", Bytes::from_static(b"clean")).await.unwrap();
    let mut keys: Vec<String> = s.list("").await.unwrap().into_iter().map(|o| o.key).collect();
    keys.sort();
    assert_eq!(keys, vec!["reports/i/r.zip", "uploads/i/r.zip"]);
    assert_eq!(s.list("uploads/").await.unwrap().len(), 1);
    s.delete("uploads/i/r.zip").await.unwrap();
    s.delete("reports/i/r.zip").await.unwrap();
    s.delete("never/existed.zip").await.unwrap();
    assert!(s.head("uploads/i/r.zip").await.unwrap().is_none());
    assert!(s.get("uploads/i/r.zip", 1024).await.unwrap().is_none());

    let resp = http.delete(bucket.delete_bucket(&creds).sign(Duration::from_secs(60))).send().await.unwrap();
    assert!(resp.status().is_success(), "delete bucket: {}", resp.status());
}
