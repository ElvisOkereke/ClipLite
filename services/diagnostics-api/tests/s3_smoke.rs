//! Optional smoke test of the real [`S3Storage`] against an S3-compatible server
//! (`docker-compose.dev.yml`). Runs only when `S3_TEST_ENDPOINT` is set, e.g.
//! `S3_TEST_ENDPOINT=http://localhost:9000 cargo test --test s3_smoke`;
//! credentials from `S3_TEST_ACCESS_KEY` / `S3_TEST_SECRET_KEY` (compose defaults).
//!
//! With `S3_TEST_BUCKET` set, the test uses that existing bucket instead of creating
//! and deleting a throwaway one (for keys that only have object access, e.g. the
//! real Cloud Storage bucket). Every key it writes is under a unique `smoke-<uuid>/`
//! prefix, and it deletes only those objects.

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
    let existing_bucket = std::env::var("S3_TEST_BUCKET").ok().filter(|b| !b.is_empty());
    let owns_bucket = existing_bucket.is_none();
    let bucket_name = existing_bucket.unwrap_or_else(|| format!("smoke-{}", uuid::Uuid::new_v4().simple()));
    // A unique prefix keeps a shared bucket's own objects out of the assertions.
    let pfx = if owns_bucket { String::new() } else { format!("smoke-{}/", uuid::Uuid::new_v4().simple()) };
    let endpoint: url::Url = endpoint.parse().unwrap();

    let bucket = Bucket::new(endpoint.clone(), UrlStyle::Path, bucket_name.clone(), "auto").unwrap();
    let creds = Credentials::new(&key_id, &secret);
    let http = reqwest::Client::new();
    if owns_bucket {
        // Create a throwaway bucket.
        let resp = http.put(bucket.create_bucket(&creds).sign(Duration::from_secs(60))).send().await.unwrap();
        assert!(resp.status().is_success(), "create bucket: {}", resp.status());
    }

    let s = S3Storage::new(endpoint, &bucket_name, &key_id, &secret).unwrap();
    let body = b"PK fake zip body".to_vec();
    let up_r = format!("{pfx}uploads/i/r.zip");
    let up_r2 = format!("{pfx}uploads/i/r2.zip");
    let rep_r = format!("{pfx}reports/i/r.zip");
    let never = format!("{pfx}never/existed.zip");

    // The presigned PUT accepts exactly the signed length...
    let p = s.presign_put(&up_r, body.len() as u64, Duration::from_secs(600));
    let mut put = http.put(&p.url).body(body.clone());
    for (k, v) in &p.headers {
        put = put.header(k, v);
    }
    let resp = put.send().await.unwrap();
    assert!(resp.status().is_success(), "presigned PUT: {}", resp.status());

    // ...and refuses another length.
    let p2 = s.presign_put(&up_r2, 4, Duration::from_secs(600));
    let resp = http.put(&p2.url).body(body.clone()).send().await.unwrap();
    assert!(!resp.status().is_success(), "a body longer than the signed length was accepted");
    assert!(s.head(&up_r2).await.unwrap().is_none());

    let head = s.head(&up_r).await.unwrap().unwrap();
    assert_eq!(head.size, body.len() as u64);
    assert_eq!(s.get(&up_r, 1024).await.unwrap().unwrap().as_ref(), body.as_slice());
    assert!(s.get(&up_r, 4).await.is_err());
    s.put(&rep_r, Bytes::from_static(b"clean")).await.unwrap();
    let mut keys: Vec<String> = s.list(&pfx).await.unwrap().into_iter().map(|o| o.key).collect();
    keys.sort();
    assert_eq!(keys, vec![rep_r.clone(), up_r.clone()]);
    assert_eq!(s.list(&format!("{pfx}uploads/")).await.unwrap().len(), 1);
    s.delete(&up_r).await.unwrap();
    s.delete(&rep_r).await.unwrap();
    s.delete(&never).await.unwrap();
    assert!(s.head(&up_r).await.unwrap().is_none());
    assert!(s.get(&up_r, 1024).await.unwrap().is_none());

    if owns_bucket {
        let resp = http.delete(bucket.delete_bucket(&creds).sign(Duration::from_secs(60))).send().await.unwrap();
        assert!(resp.status().is_success(), "delete bucket: {}", resp.status());
    }
}
