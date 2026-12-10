//! Bucket access behind [`Storage`]: [`S3Storage`] (Cloudflare R2 or any S3 API, signed
//! with `rusty-s3`, sent with `reqwest`) and [`MemoryStorage`], an in-memory fake for tests.
//!
//! Presigned URLs carry a signature and are never logged; `reqwest` errors are logged
//! without their URL (`without_url`).

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{anyhow, bail, Context};
use async_trait::async_trait;
use bytes::Bytes;
use chrono::{DateTime, Utc};
use rusty_s3::{Bucket, Credentials, S3Action, UrlStyle};

/// A presigned PUT: the client must send every header unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresignedPut {
    pub url: String,
    pub headers: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectInfo {
    pub key: String,
    pub size: u64,
    pub last_modified: DateTime<Utc>,
}

#[async_trait]
pub trait Storage: Send + Sync + 'static {
    /// A PUT URL for `key` that only accepts a body of exactly `content_length` bytes.
    fn presign_put(&self, key: &str, content_length: u64, expires: Duration) -> PresignedPut;
    /// A GET URL for `key` (dashboard downloads).
    fn presign_get(&self, key: &str, expires: Duration) -> String;
    async fn head(&self, key: &str) -> anyhow::Result<Option<ObjectInfo>>;
    /// The object's bytes; fails if it is larger than `max_bytes`.
    async fn get(&self, key: &str, max_bytes: u64) -> anyhow::Result<Option<Bytes>>;
    async fn put(&self, key: &str, body: Bytes) -> anyhow::Result<()>;
    /// Deleting a missing object succeeds.
    async fn delete(&self, key: &str) -> anyhow::Result<()>;
    /// Every object whose key starts with `prefix` (all pages).
    async fn list(&self, prefix: &str) -> anyhow::Result<Vec<ObjectInfo>>;
}

// ---------------------------------------------------------------------------------------
// S3 / R2

/// Lifetime of the URLs the server signs for its own requests.
const SELF_SIGN_EXPIRY: Duration = Duration::from_secs(60);

pub struct S3Storage {
    bucket: Bucket,
    credentials: Credentials,
    http: reqwest::Client,
}

impl S3Storage {
    /// Path-style addressing, region `auto` (GCS, R2 and MinIO accept it).
    pub fn new(endpoint: url::Url, bucket: &str, access_key_id: &str, secret_access_key: &str) -> anyhow::Result<Self> {
        let bucket = Bucket::new(endpoint, UrlStyle::Path, bucket.to_string(), "auto")
            .map_err(|e| anyhow!("invalid bucket configuration: {e}"))?;
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(60))
            .connect_timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .context("build HTTP client")?;
        Ok(S3Storage { bucket, credentials: Credentials::new(access_key_id, secret_access_key), http })
    }

    async fn send(&self, req: reqwest::RequestBuilder, what: &str) -> anyhow::Result<reqwest::Response> {
        req.send().await.map_err(|e| anyhow!("{what}: {}", e.without_url()))
    }
}

/// A `Last-Modified` header; missing or unparsable means the epoch, so the reaper
/// treats the object as old rather than forever new.
fn http_date(v: Option<&str>) -> DateTime<Utc> {
    v.and_then(|v| DateTime::parse_from_rfc2822(v).ok()).map_or(DateTime::<Utc>::UNIX_EPOCH, |d| d.with_timezone(&Utc))
}

/// A ListObjectsV2 `LastModified`; same fallback as [`http_date`].
fn list_date(v: Option<&str>) -> DateTime<Utc> {
    v.and_then(|v| DateTime::parse_from_rfc3339(v).ok()).map_or(DateTime::<Utc>::UNIX_EPOCH, |d| d.with_timezone(&Utc))
}

/// The XML namespace S3 (and MinIO) put on a ListObjectsV2 response; rusty-s3 requires it.
const S3_LIST_NAMESPACE: &str = "http://s3.amazonaws.com/doc/2006-03-01/";
/// Google Cloud Storage's XML API returns the same layout under its own namespace.
const GCS_LIST_NAMESPACE: &str = "http://doc.s3.amazonaws.com/2006-03-01";

/// Parse a ListObjectsV2 response from S3, MinIO or GCS. GCS's namespace (which it
/// writes in single quotes) is swapped for S3's first. Only the first occurrence is
/// replaced: the root element's `xmlns` comes before any object key.
fn parse_list(text: &str) -> anyhow::Result<rusty_s3::actions::ListObjectsV2Response> {
    let text = if text.contains(GCS_LIST_NAMESPACE) {
        std::borrow::Cow::Owned(text.replacen(GCS_LIST_NAMESPACE, S3_LIST_NAMESPACE, 1))
    } else {
        std::borrow::Cow::Borrowed(text)
    };
    rusty_s3::actions::ListObjectsV2::parse_response(&text).map_err(|e| anyhow!("{e}"))
}

fn status_error(what: &str, status: reqwest::StatusCode) -> anyhow::Error {
    anyhow!("{what}: bucket returned HTTP {status}")
}

#[async_trait]
impl Storage for S3Storage {
    fn presign_put(&self, key: &str, content_length: u64, expires: Duration) -> PresignedPut {
        let len = content_length.to_string();
        let mut action = self.bucket.put_object(Some(&self.credentials), key);
        // Signed header: the bucket rejects a body of any other length.
        action.headers_mut().insert("content-length", len.clone());
        let url = action.sign(expires).to_string();
        PresignedPut { url, headers: BTreeMap::from([("content-length".to_string(), len)]) }
    }

    fn presign_get(&self, key: &str, expires: Duration) -> String {
        self.bucket.get_object(Some(&self.credentials), key).sign(expires).to_string()
    }

    async fn head(&self, key: &str) -> anyhow::Result<Option<ObjectInfo>> {
        let url = self.bucket.head_object(Some(&self.credentials), key).sign(SELF_SIGN_EXPIRY);
        let resp = self.send(self.http.head(url), "HEAD object").await?;
        match resp.status() {
            s if s.is_success() => {
                let h = resp.headers();
                let size = h
                    .get(reqwest::header::CONTENT_LENGTH)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.parse().ok())
                    .context("HEAD object: no content-length")?;
                let last_modified = http_date(h.get(reqwest::header::LAST_MODIFIED).and_then(|v| v.to_str().ok()));
                Ok(Some(ObjectInfo { key: key.to_string(), size, last_modified }))
            }
            reqwest::StatusCode::NOT_FOUND => Ok(None),
            s => Err(status_error("HEAD object", s)),
        }
    }

    async fn get(&self, key: &str, max_bytes: u64) -> anyhow::Result<Option<Bytes>> {
        let url = self.bucket.get_object(Some(&self.credentials), key).sign(SELF_SIGN_EXPIRY);
        let mut resp = self.send(self.http.get(url), "GET object").await?;
        match resp.status() {
            s if s.is_success() => {
                let mut buf = Vec::new();
                while let Some(chunk) = resp.chunk().await.map_err(|e| anyhow!("GET object: {}", e.without_url()))? {
                    if (buf.len() + chunk.len()) as u64 > max_bytes {
                        bail!("GET object: larger than {max_bytes} bytes");
                    }
                    buf.extend_from_slice(&chunk);
                }
                Ok(Some(Bytes::from(buf)))
            }
            reqwest::StatusCode::NOT_FOUND => Ok(None),
            s => Err(status_error("GET object", s)),
        }
    }

    async fn put(&self, key: &str, body: Bytes) -> anyhow::Result<()> {
        let url = self.bucket.put_object(Some(&self.credentials), key).sign(SELF_SIGN_EXPIRY);
        let resp = self.send(self.http.put(url).body(body), "PUT object").await?;
        if resp.status().is_success() {
            Ok(())
        } else {
            Err(status_error("PUT object", resp.status()))
        }
    }

    async fn delete(&self, key: &str) -> anyhow::Result<()> {
        let url = self.bucket.delete_object(Some(&self.credentials), key).sign(SELF_SIGN_EXPIRY);
        let resp = self.send(self.http.delete(url), "DELETE object").await?;
        match resp.status() {
            s if s.is_success() || s == reqwest::StatusCode::NOT_FOUND => Ok(()),
            s => Err(status_error("DELETE object", s)),
        }
    }

    async fn list(&self, prefix: &str) -> anyhow::Result<Vec<ObjectInfo>> {
        let mut out = Vec::new();
        let mut token: Option<String> = None;
        loop {
            let mut action = self.bucket.list_objects_v2(Some(&self.credentials));
            action.with_prefix(prefix);
            if let Some(t) = &token {
                action.with_continuation_token(t.clone());
            }
            let url = action.sign(SELF_SIGN_EXPIRY);
            let resp = self.send(self.http.get(url), "LIST objects").await?;
            if !resp.status().is_success() {
                return Err(status_error("LIST objects", resp.status()));
            }
            let text = resp.text().await.map_err(|e| anyhow!("LIST objects: {}", e.without_url()))?;
            let parsed = parse_list(&text).map_err(|e| anyhow!("LIST objects: unreadable response: {e}"))?;
            for c in parsed.contents {
                let last_modified = list_date(c.last_modified.as_deref());
                out.push(ObjectInfo { key: c.key, size: c.size.unwrap_or(0), last_modified });
            }
            match parsed.next_continuation_token {
                Some(t) if !t.is_empty() => token = Some(t),
                _ => break,
            }
        }
        Ok(out)
    }
}

// ---------------------------------------------------------------------------------------
// In-memory fake

const FAKE_BASE: &str = "https://fake-bucket.invalid/";

/// What [`MemoryStorage::presign_put`] handed out, recovered from its URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakePresign {
    pub key: String,
    pub content_length: u64,
    pub expires: Duration,
}

struct MemObject {
    bytes: Bytes,
    last_modified: DateTime<Utc>,
}

/// A bucket in memory. Presigned URLs look like
/// `https://fake-bucket.invalid/<key>?n=<id>`; [`MemoryStorage::upload_presigned`] plays
/// the client's PUT and enforces the signed content length like R2 does.
#[derive(Default)]
pub struct MemoryStorage {
    objects: Mutex<BTreeMap<String, MemObject>>,
    presigns: Mutex<BTreeMap<String, FakePresign>>,
}

impl MemoryStorage {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&self, key: &str, bytes: Vec<u8>) {
        self.insert_at(key, bytes, Utc::now());
    }

    pub fn insert_at(&self, key: &str, bytes: Vec<u8>, last_modified: DateTime<Utc>) {
        self.objects.lock().unwrap().insert(key.to_string(), MemObject { bytes: Bytes::from(bytes), last_modified });
    }

    pub fn set_modified(&self, key: &str, last_modified: DateTime<Utc>) {
        if let Some(o) = self.objects.lock().unwrap().get_mut(key) {
            o.last_modified = last_modified;
        }
    }

    pub fn get_bytes(&self, key: &str) -> Option<Bytes> {
        self.objects.lock().unwrap().get(key).map(|o| o.bytes.clone())
    }

    /// All keys, sorted.
    pub fn keys(&self) -> Vec<String> {
        self.objects.lock().unwrap().keys().cloned().collect()
    }

    pub fn presigned_for(&self, url: &str) -> Option<FakePresign> {
        self.presigns.lock().unwrap().get(url).cloned()
    }

    /// The client's PUT to a presigned URL.
    pub fn upload_presigned(&self, url: &str, body: &[u8]) -> anyhow::Result<()> {
        let p = self.presigned_for(url).context("unknown presigned URL")?;
        if body.len() as u64 != p.content_length {
            bail!("signed content-length {} does not match body of {} bytes", p.content_length, body.len());
        }
        self.insert(&p.key, body.to_vec());
        Ok(())
    }
}

#[async_trait]
impl Storage for MemoryStorage {
    fn presign_put(&self, key: &str, content_length: u64, expires: Duration) -> PresignedPut {
        let mut presigns = self.presigns.lock().unwrap();
        let url = format!("{FAKE_BASE}{key}?n={}", presigns.len());
        presigns.insert(url.clone(), FakePresign { key: key.to_string(), content_length, expires });
        PresignedPut { url, headers: BTreeMap::from([("content-length".to_string(), content_length.to_string())]) }
    }

    fn presign_get(&self, key: &str, expires: Duration) -> String {
        format!("{FAKE_BASE}{key}?get=1&expires={}", expires.as_secs())
    }

    async fn head(&self, key: &str) -> anyhow::Result<Option<ObjectInfo>> {
        Ok(self.objects.lock().unwrap().get(key).map(|o| ObjectInfo {
            key: key.to_string(),
            size: o.bytes.len() as u64,
            last_modified: o.last_modified,
        }))
    }

    async fn get(&self, key: &str, max_bytes: u64) -> anyhow::Result<Option<Bytes>> {
        match self.get_bytes(key) {
            Some(b) if b.len() as u64 > max_bytes => bail!("larger than {max_bytes} bytes"),
            other => Ok(other),
        }
    }

    async fn put(&self, key: &str, body: Bytes) -> anyhow::Result<()> {
        self.insert(key, body.to_vec());
        Ok(())
    }

    async fn delete(&self, key: &str) -> anyhow::Result<()> {
        self.objects.lock().unwrap().remove(key);
        Ok(())
    }

    async fn list(&self, prefix: &str) -> anyhow::Result<Vec<ObjectInfo>> {
        Ok(self
            .objects
            .lock()
            .unwrap()
            .iter()
            .filter(|(k, _)| k.starts_with(prefix))
            .map(|(k, o)| ObjectInfo { key: k.clone(), size: o.bytes.len() as u64, last_modified: o.last_modified })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shape Google Cloud Storage's XML API returns for `list-type=2`: S3's
    /// layout, but under GCS's own namespace in single quotes, plus GCS-only elements.
    /// Captured from a real bucket (bucket name shortened).
    const GCS_LIST: &str = r#"<?xml version='1.0' encoding='UTF-8'?><ListBucketResult xmlns='http://doc.s3.amazonaws.com/2006-03-01'><Name>b</Name><Prefix>pending/</Prefix><KeyCount>1</KeyCount><IsTruncated>false</IsTruncated><Contents><Key>pending/ns-probe.txt</Key><Generation>1796939479266887</Generation><MetaGeneration>1</MetaGeneration><LastModified>2026-12-10T21:51:19.272Z</LastModified><ETag>"9dd4e461268c8034f5c8564e155c67a6"</ETag><Size>1</Size></Contents></ListBucketResult>"#;

    #[test]
    fn parses_a_gcs_list_response() {
        let parsed = parse_list(GCS_LIST).expect("GCS list parses");
        assert_eq!(parsed.contents.len(), 1);
        assert_eq!(parsed.contents[0].key, "pending/ns-probe.txt");
        assert_eq!(parsed.contents[0].size, Some(1));
        assert_eq!(parsed.next_continuation_token, None);
    }

    #[test]
    fn parses_a_truncated_gcs_list_with_a_continuation_token() {
        let page = GCS_LIST.replace(
            "<IsTruncated>false</IsTruncated>",
            "<IsTruncated>true</IsTruncated><NextContinuationToken>tok</NextContinuationToken>",
        );
        assert_eq!(parse_list(&page).expect("parses").next_continuation_token.as_deref(), Some("tok"));
    }

    #[test]
    fn parses_an_s3_list_response_unchanged() {
        let s3 = GCS_LIST.replace(GCS_LIST_NAMESPACE, S3_LIST_NAMESPACE);
        assert_eq!(parse_list(&s3).expect("S3 list parses").contents[0].key, "pending/ns-probe.txt");
    }

    #[test]
    fn unparsable_dates_fall_back_to_the_epoch() {
        // So the reaper treats such objects as old and can collect them.
        assert_eq!(http_date(None), DateTime::<Utc>::UNIX_EPOCH);
        assert_eq!(http_date(Some("yesterday-ish")), DateTime::<Utc>::UNIX_EPOCH);
        assert_eq!(list_date(Some("not a date")), DateTime::<Utc>::UNIX_EPOCH);
        assert_eq!(list_date(None), DateTime::<Utc>::UNIX_EPOCH);
        assert_eq!(http_date(Some("Wed, 09 Dec 2026 12:00:00 GMT")).to_rfc3339(), "2026-12-09T12:00:00+00:00");
        assert_eq!(list_date(Some("2026-12-09T12:00:00.000Z")).to_rfc3339(), "2026-12-09T12:00:00+00:00");
    }

    fn s3() -> S3Storage {
        S3Storage::new(
            "https://acct.r2.cloudflarestorage.com".parse().unwrap(),
            "cliplite-diagnostics",
            "AKID",
            "SECRET",
        )
        .unwrap()
    }

    #[test]
    fn s3_presigned_put_signs_content_length_and_expiry() {
        let p = s3().presign_put("uploads/a/b.zip", 4321, Duration::from_secs(600));
        let url = url::Url::parse(&p.url).unwrap();
        assert_eq!(url.path(), "/cliplite-diagnostics/uploads/a/b.zip");
        let q: BTreeMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(q["X-Amz-Expires"], "600");
        assert_eq!(q["X-Amz-SignedHeaders"], "content-length;host");
        assert!(q.contains_key("X-Amz-Signature"));
        assert!(!p.url.contains("SECRET"));
        assert_eq!(p.headers, BTreeMap::from([("content-length".to_string(), "4321".to_string())]));
    }

    #[test]
    fn s3_presigned_get_expires() {
        let url = url::Url::parse(&s3().presign_get("reports/a/b.zip", Duration::from_secs(300))).unwrap();
        let q: BTreeMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(q["X-Amz-Expires"], "300");
    }

    #[tokio::test]
    async fn memory_storage_round_trip() {
        let m = MemoryStorage::new();
        let p = m.presign_put("uploads/x.zip", 3, Duration::from_secs(600));
        assert!(m.upload_presigned(&p.url, b"abcd").is_err());
        m.upload_presigned(&p.url, b"abc").unwrap();
        assert_eq!(m.head("uploads/x.zip").await.unwrap().unwrap().size, 3);
        assert!(m.get("uploads/x.zip", 2).await.is_err());
        assert_eq!(m.list("uploads/").await.unwrap().len(), 1);
        m.delete("uploads/x.zip").await.unwrap();
        assert!(m.head("uploads/x.zip").await.unwrap().is_none());
        m.delete("uploads/x.zip").await.unwrap();
    }
}
