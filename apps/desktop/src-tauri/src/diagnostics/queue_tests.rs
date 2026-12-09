use super::*;
use crate::diagnostics::client::{HttpRequest, HttpResponse, Method, Transport};
use crate::diagnostics::identity;
use cliplite_diag::{
    CreateReportResponse, FingerprintInputs, FpsBucket, GpuVendor, ReportManifest, SeenAgainRequest, SystemInfo, Trigger,
    TriggerKind, AUTH_HEADER, SCHEMA_VERSION,
};
use std::collections::BTreeMap;
use std::io::Write;
use std::sync::Mutex;

const BASE: &str = "https://diag.example";
const T0: u64 = 1_800_000_000;
const HOUR: u64 = 3600;

fn tmp_root(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("cliplite queue {tag} {}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

type Responder = Box<dyn Fn(&HttpRequest) -> Result<HttpResponse, String> + Send + Sync>;

/// Records every request; answers with `respond` (a working server by default).
struct Fake {
    log: Mutex<Vec<HttpRequest>>,
    respond: Mutex<Responder>,
}

impl Fake {
    fn ok() -> Fake {
        Fake { log: Mutex::new(Vec::new()), respond: Mutex::new(Box::new(server_ok)) }
    }
    fn set(&self, r: impl Fn(&HttpRequest) -> Result<HttpResponse, String> + Send + Sync + 'static) {
        *self.respond.lock().unwrap() = Box::new(r);
    }
    fn take(&self) -> Vec<HttpRequest> {
        std::mem::take(&mut *self.log.lock().unwrap())
    }
}

impl Transport for Fake {
    fn send(&self, req: HttpRequest) -> Result<HttpResponse, String> {
        let out = (self.respond.lock().unwrap())(&req);
        self.log.lock().unwrap().push(req);
        out
    }
}

fn resp(status: u16, body: &str) -> Result<HttpResponse, String> {
    Ok(HttpResponse { status, retry_after: None, body: body.as_bytes().to_vec() })
}

fn server_ok(req: &HttpRequest) -> Result<HttpResponse, String> {
    match req.method {
        Method::Post if req.url == format!("{BASE}/v1/reports") => {
            let mut upload_headers = BTreeMap::new();
            upload_headers.insert("x-signed-length".to_string(), req_len(req).to_string());
            let r = CreateReportResponse {
                report_id: "rep-1".into(),
                upload_url: "https://bucket.example/put/rep-1".into(),
                expires_in_s: 600,
                upload_headers,
            };
            resp(200, &serde_json::to_string(&r).unwrap())
        }
        Method::Put => resp(200, ""),
        Method::Post => resp(200, "{}"),
        Method::Delete => resp(204, ""),
    }
}

fn req_len(req: &HttpRequest) -> u64 {
    let v: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
    v["bundle_bytes"].as_u64().unwrap()
}

fn net_down(_: &HttpRequest) -> Result<HttpResponse, String> {
    Err("connection refused".into())
}

fn manifest(fp_detail: &str, app_version: &str) -> ReportManifest {
    ReportManifest {
        schema_version: SCHEMA_VERSION,
        report_local_id: "local".into(),
        install_id: String::new(),
        app_version: app_version.into(),
        git_sha: "unknown".into(),
        created_at: "2027-01-01T00:00:00Z".into(),
        trigger: Trigger { kind: TriggerKind::SaveFailed, detail: "save failed".into() },
        system: SystemInfo {
            os_build: "10.0.19045".into(),
            cpu: "Synthetic CPU".into(),
            ram_mb: 16384,
            gpus: vec![],
            displays: vec![],
            hybrid: false,
            encoder_detected: "libx264".into(),
            encoder_used: "libx264".into(),
            capture_source: "ddagrab".into(),
        },
        settings: serde_json::json!({}),
        health: vec![],
        clip_timing: None,
        note: None,
        fingerprint_inputs: FingerprintInputs {
            trigger: TriggerKind::SaveFailed,
            fps_bucket: FpsBucket::Ok,
            gpu_vendor: GpuVendor::Intel,
            hybrid: false,
            encoder: "libx264".into(),
            capture_source: "ddagrab".into(),
            error_template: Some(fp_detail.into()),
        },
    }
}

/// A report zip in `pending/` like `report::build` writes (`pad` stored bytes extra).
fn write_report(q: &Queue, n: u32, m: &ReportManifest, pad: usize) -> PathBuf {
    std::fs::create_dir_all(q.pending_dir()).unwrap();
    let path = q.pending_dir().join(format!("report-{}-{n:04}.zip", T0 + n as u64));
    let mut z = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
    let stored = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    z.start_file("manifest.json", stored).unwrap();
    z.write_all(&serde_json::to_vec(m).unwrap()).unwrap();
    if pad > 0 {
        z.start_file("logs/app.log", stored).unwrap();
        z.write_all(&vec![b'x'; pad]).unwrap();
    }
    z.finish().unwrap();
    path
}

fn consented(root: &Path) -> UploadConfig {
    identity::load_or_create(root).unwrap();
    UploadConfig { consent: true, endpoint: BASE.into() }
}

fn bearer_of(req: &HttpRequest) -> Option<String> {
    req.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(AUTH_HEADER)).map(|(_, v)| v.clone())
}

#[test]
fn queue_caps_and_backoff() {
    let root = tmp_root("caps");
    let q = Queue::with_limits(&root, QueueLimits { max_reports: 20, max_bytes: 50 * 1024 * 1024 });
    let cfg = consented(&root);
    // 25 reports: the 5 oldest are dropped.
    for n in 0..25 {
        let p = write_report(&q, n, &manifest(&format!("err {n}"), "1.0.0"), 0);
        q.enqueue(&p, false, T0 + n as u64).unwrap();
    }
    let items = q.items();
    assert_eq!(items.len(), 20);
    assert!(items[0].0.file_name().unwrap().to_string_lossy().ends_with("0005.zip"), "{:?}", items[0].0);

    // Byte cap: 1 MB reports under a 3.5 MB cap keep the newest 3.
    let root_b = tmp_root("caps bytes");
    let qb = Queue::with_limits(&root_b, QueueLimits { max_reports: 20, max_bytes: 3_500_000 });
    for n in 0..6 {
        let p = write_report(&qb, n, &manifest(&format!("big {n}"), "1.0.0"), 1_000_000);
        qb.enqueue(&p, false, T0 + n as u64).unwrap();
    }
    let names: Vec<String> = qb.items().iter().map(|(p, _)| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
    assert_eq!(names.len(), 3, "{names:?}");
    assert!(names[0].ends_with("0003.zip"));

    // Server down for days: exponential backoff 1 min -> 1 h, no request before next_try.
    let fake = Fake::ok();
    fake.set(net_down);
    let mut now = T0 + 100;
    let mut waits = Vec::new();
    for _ in 0..9 {
        let s = q.process(&fake, &cfg, now);
        assert_eq!(s.retry, 1, "the pass stops at the first network failure");
        assert_eq!(fake.take().len(), 1);
        let next = q.items()[0].1.next_try;
        waits.push(next - now);
        // Nothing is tried before next_try.
        q.process(&fake, &cfg, next - 1);
        assert!(fake.take().is_empty());
        now = next;
    }
    assert_eq!(waits, [60, 120, 240, 480, 960, 1920, 3600, 3600, 3600]);
    assert_eq!(q.items().len(), 20, "the queue stays within its caps while offline");
    assert_eq!(backoff_s(1), 60);
    assert_eq!(backoff_s(40), 3600);

    // Server back: the queue drains (all distinct fingerprints: full uploads).
    fake.set(server_ok);
    let mut sent = 0;
    for _ in 0..5 {
        sent += q.process(&fake, &cfg, now + 10 * HOUR).sent;
    }
    assert_eq!(sent, 20);
    assert!(q.items().is_empty());
    assert!(q.pending_dir().read_dir().unwrap().next().is_none(), "zips and sidecars removed");
    assert_eq!(q.last_sent(), Some(now + 10 * HOUR));
}

#[test]
fn upload_flow_sends_bearer_hash_and_upload_headers() {
    let root = tmp_root("flow");
    let q = Queue::new(&root);
    let cfg = consented(&root);
    let id = identity::load(&root).unwrap();
    let p = write_report(&q, 1, &manifest("e", "1.0.0"), 10);
    let size = std::fs::metadata(&p).unwrap().len();
    q.enqueue(&p, false, T0).unwrap();
    let fake = Fake::ok();
    assert_eq!(q.process(&fake, &cfg, T0).sent, 1);
    let reqs = fake.take();
    assert_eq!(reqs.len(), 3);
    let want = format!("Bearer {}", id.install_secret);
    assert_eq!(bearer_of(&reqs[0]).as_deref(), Some(want.as_str()), "create carries the bearer");
    let body: serde_json::Value = serde_json::from_slice(&reqs[0].body).unwrap();
    assert_eq!(body["install_secret_hash"], id.secret_hash());
    assert_eq!(body["bundle_bytes"], size);
    assert_eq!(body["manifest"]["install_id"], id.install_id, "the request names the current install");
    assert_eq!(reqs[1].method, Method::Put);
    assert_eq!(reqs[1].url, "https://bucket.example/put/rep-1");
    assert!(reqs[1].headers.contains(&("x-signed-length".to_string(), size.to_string())), "{:?}", reqs[1].headers);
    assert_eq!(reqs[1].body.len() as u64, size);
    assert!(bearer_of(&reqs[1]).is_none(), "the secret never goes to the bucket");
    assert_eq!(reqs[2].url, format!("{BASE}/v1/reports/rep-1/complete"));
    assert_eq!(bearer_of(&reqs[2]).as_deref(), Some(want.as_str()));
}

#[test]
fn dedup_sends_seen_again_within_24h() {
    let root = tmp_root("dedup");
    let q = Queue::new(&root);
    let cfg = consented(&root);
    let id = identity::load(&root).unwrap();
    let fake = Fake::ok();
    let m = manifest("same error", "1.0.0");
    let p = write_report(&q, 1, &m, 0);
    q.enqueue(&p, false, T0).unwrap();
    assert_eq!(q.process(&fake, &cfg, T0).sent, 1);
    fake.take();

    // Two more within 24 h: one seen-again ping with count 2, no bundle.
    for n in 2..4 {
        let p = write_report(&q, n, &m, 0);
        q.enqueue(&p, false, T0 + HOUR).unwrap();
    }
    let s = q.process(&fake, &cfg, T0 + 2 * HOUR);
    assert_eq!((s.sent, s.seen_again), (0, 1));
    let reqs = fake.take();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].url, format!("{BASE}/v1/reports/seen-again"));
    assert_eq!(bearer_of(&reqs[0]), Some(format!("Bearer {}", id.install_secret)));
    let body: SeenAgainRequest = serde_json::from_slice(&reqs[0].body).unwrap();
    assert_eq!(body.install_id, id.install_id);
    assert_eq!(body.fingerprint, cliplite_diag::fingerprint(&m.fingerprint_inputs));
    assert_eq!((body.app_version.as_str(), body.count), ("1.0.0", 2));
    assert!(q.items().is_empty());

    // After 24 h: a full report again.
    let p = write_report(&q, 5, &m, 0);
    q.enqueue(&p, false, T0 + 25 * HOUR).unwrap();
    assert_eq!(q.process(&fake, &cfg, T0 + 25 * HOUR).sent, 1);
    assert_eq!(fake.take().len(), 3);

    // A manual report is always sent in full.
    let p = write_report(&q, 6, &m, 0);
    q.enqueue(&p, true, T0 + 26 * HOUR).unwrap();
    assert_eq!(q.process(&fake, &cfg, T0 + 26 * HOUR).sent, 1);
}

#[test]
fn new_app_version_sends_full_report() {
    let root = tmp_root("version");
    let q = Queue::new(&root);
    let cfg = consented(&root);
    let fake = Fake::ok();
    let p = write_report(&q, 1, &manifest("same", "1.0.0"), 0);
    q.enqueue(&p, false, T0).unwrap();
    q.process(&fake, &cfg, T0);
    fake.take();
    let p = write_report(&q, 2, &manifest("same", "1.0.1"), 0);
    q.enqueue(&p, false, T0 + 60).unwrap();
    let s = q.process(&fake, &cfg, T0 + 60);
    assert_eq!((s.sent, s.seen_again), (1, 0));
    assert_eq!(fake.take()[0].url, format!("{BASE}/v1/reports"));
}

#[test]
fn delete_rotates_and_clears_queue() {
    let root = tmp_root("delete");
    let q = Queue::new(&root);
    consented(&root);
    let old = identity::load(&root).unwrap();
    let fake = Fake::ok();
    for n in 0..3 {
        let p = write_report(&q, n, &manifest(&format!("e{n}"), "1.0.0"), 0);
        q.enqueue(&p, false, T0).unwrap();
    }
    assert_eq!(q.delete_my_data(&fake, BASE), DeleteOutcome::Deleted);
    let reqs = fake.take();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].method, Method::Delete);
    assert_eq!(reqs[0].url, format!("{BASE}/v1/installs/{}", old.install_id));
    assert_eq!(bearer_of(&reqs[0]), Some(format!("Bearer {}", old.install_secret)));
    let new = identity::load(&root).unwrap();
    assert_ne!(new.install_id, old.install_id);
    assert_ne!(new.install_secret, old.install_secret);
    assert!(q.items().is_empty());
    assert_eq!(q.last_sent(), None);

    // Offline: the delete is queued with the old secret and retried later,
    // even with consent off.
    let p = write_report(&q, 9, &manifest("x", "1.0.0"), 0);
    q.enqueue(&p, false, T0).unwrap();
    fake.set(net_down);
    assert_eq!(q.delete_my_data(&fake, BASE), DeleteOutcome::Queued);
    fake.take();
    assert!(q.items().is_empty());
    let off = UploadConfig { consent: false, endpoint: BASE.into() };
    fake.set(server_ok);
    q.process(&fake, &off, T0 + HOUR);
    let reqs = fake.take();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].url, format!("{BASE}/v1/installs/{}", new.install_id));
    assert_eq!(bearer_of(&reqs[0]), Some(format!("Bearer {}", new.install_secret)));
    q.process(&fake, &off, T0 + 2 * HOUR);
    assert!(fake.take().is_empty(), "the queued delete is done once");

    // A 410 (install deleted elsewhere) rotates the identity and drops the queue.
    let cfg = consented(&root);
    let before = identity::load(&root).unwrap();
    let p = write_report(&q, 10, &manifest("y", "1.0.0"), 0);
    q.enqueue(&p, false, T0).unwrap();
    fake.set(|_| resp(410, r#"{"code":"gone","message":"install deleted"}"#));
    q.process(&fake, &cfg, T0 + 3 * HOUR);
    assert_ne!(identity::load(&root).unwrap().install_id, before.install_id);
    assert!(q.items().is_empty());
}

#[test]
fn api_errors_drop_block_or_wait() {
    let root = tmp_root("errors");
    let q = Queue::new(&root);
    let cfg = consented(&root);
    let fake = Fake::ok();
    // 400 and 413: dropped, never retried.
    for (n, status) in [(1u32, 400u16), (2, 413)] {
        let p = write_report(&q, n, &manifest(&format!("e{n}"), "1.0.0"), 0);
        q.enqueue(&p, false, T0).unwrap();
        fake.set(move |_| resp(status, r#"{"code":"bad","message":"no"}"#));
        assert_eq!(q.process(&fake, &cfg, T0).dropped, 1, "{status}");
        assert!(q.items().is_empty());
    }
    // 429: nothing is tried before retry_after_s.
    let p = write_report(&q, 3, &manifest("e3", "1.0.0"), 0);
    q.enqueue(&p, false, T0).unwrap();
    fake.set(|_| resp(429, r#"{"code":"rate","message":"slow down","retry_after_s":900}"#));
    q.process(&fake, &cfg, T0);
    fake.take();
    fake.set(server_ok);
    q.process(&fake, &cfg, T0 + 899);
    assert!(fake.take().is_empty());
    assert_eq!(q.process(&fake, &cfg, T0 + 900).sent, 1);
    // 401: no retry until the identity rotates.
    let p = write_report(&q, 4, &manifest("e4", "1.0.0"), 0);
    q.enqueue(&p, false, T0).unwrap();
    fake.take();
    fake.set(|_| resp(401, r#"{"code":"auth","message":"bad secret"}"#));
    q.process(&fake, &cfg, T0 + 1000);
    assert_eq!(fake.take().len(), 1);
    fake.set(server_ok);
    q.process(&fake, &cfg, T0 + 100 * HOUR);
    assert!(fake.take().is_empty(), "blocked while the identity is unchanged");
    assert_eq!(q.items().len(), 1, "kept, not dropped");
    identity::rotate(&root).unwrap();
    assert_eq!(q.process(&fake, &cfg, T0 + 100 * HOUR).sent, 1);
}

#[test]
fn no_upload_without_consent() {
    // Consent gates building too (manual send builds a preview first).
    assert!(!should_build(None, false));
    assert!(!should_build(Some(false), false));
    assert!(should_build(Some(true), false));
    assert!(should_build(None, true));
    assert!(should_build(Some(false), true));

    let root = tmp_root("consent");
    let q = Queue::new(&root);
    identity::load_or_create(&root).unwrap();
    let fake = Fake::ok();
    let p = write_report(&q, 1, &manifest("e", "1.0.0"), 0);
    q.enqueue(&p, false, T0).unwrap();
    let off = UploadConfig { consent: false, endpoint: BASE.into() };
    assert_eq!(q.process(&fake, &off, T0), PassSummary::default());
    assert!(fake.take().is_empty());
    // A manual report the user confirmed is sent even with automatic sending off.
    let p = write_report(&q, 2, &manifest("m", "1.0.0"), 0);
    q.enqueue(&p, true, T0).unwrap();
    assert_eq!(q.process(&fake, &off, T0).sent, 1);
    assert_eq!(fake.take().len(), 3);
    assert_eq!(q.items().len(), 1, "the automatic report stays queued");
    // Turning consent off clears what was queued.
    q.clear();
    assert!(q.items().is_empty());
}

#[test]
fn endpoint_empty_disables_upload() {
    let root = tmp_root("endpoint");
    let q = Queue::new(&root);
    identity::load_or_create(&root).unwrap();
    let fake = Fake::ok();
    let p = write_report(&q, 1, &manifest("e", "1.0.0"), 0);
    q.enqueue(&p, true, T0).unwrap();
    for endpoint in ["", "   "] {
        let cfg = UploadConfig { consent: true, endpoint: endpoint.into() };
        assert_eq!(q.process(&fake, &cfg, T0), PassSummary::default());
    }
    assert!(fake.take().is_empty());
    assert_eq!(q.items().len(), 1);
    assert!(!upload_enabled(""));
    assert!(upload_enabled(BASE));
}

#[test]
fn previews_are_promoted_only_from_the_preview_folder() {
    let root = tmp_root("preview");
    let q = Queue::new(&root);
    std::fs::create_dir_all(q.preview_dir()).unwrap();
    let m = manifest("manual", "1.0.0");
    // Build three previews in preview/ (write_report writes to pending/: move them).
    let mut previews = Vec::new();
    for n in 0..3 {
        let p = write_report(&q, n, &m, 0);
        let dest = q.preview_dir().join(p.file_name().unwrap());
        std::fs::rename(&p, &dest).unwrap();
        previews.push(dest);
    }
    q.prune_previews(2);
    assert!(!previews[0].exists() && previews[1].exists() && previews[2].exists(), "oldest preview pruned");

    // Outside the preview folder, or not a zip: refused.
    let outside = write_report(&q, 7, &m, 0);
    assert!(q.promote_preview(&outside, T0).is_err());
    let txt = q.preview_dir().join("notes.txt");
    std::fs::write(&txt, "x").unwrap();
    assert!(q.promote_preview(&txt, T0).is_err());
    assert!(q.promote_preview(&q.preview_dir().join("..").join("pending").join(outside.file_name().unwrap()), T0).is_err());
    std::fs::remove_file(&outside).unwrap();

    let dest = q.promote_preview(&previews[2], T0).unwrap();
    assert!(!previews[2].exists());
    let items = q.items();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].0, dest);
    assert!(items[0].1.manual);
}
