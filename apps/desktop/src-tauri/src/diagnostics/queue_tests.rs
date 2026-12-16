use super::*;
use crate::diagnostics::client::{put_timeout, HttpRequest, HttpResponse, Method, Transport, TransportError};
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

type Responder = Box<dyn Fn(&HttpRequest) -> Result<HttpResponse, TransportError> + Send + Sync>;

/// Records every request; answers with `respond` (a working server by default).
struct Fake {
    log: Mutex<Vec<HttpRequest>>,
    respond: Mutex<Responder>,
}

impl Fake {
    fn ok() -> Fake {
        Fake { log: Mutex::new(Vec::new()), respond: Mutex::new(Box::new(server_ok)) }
    }
    fn set(&self, r: impl Fn(&HttpRequest) -> Result<HttpResponse, TransportError> + Send + Sync + 'static) {
        *self.respond.lock().unwrap() = Box::new(r);
    }
    fn take(&self) -> Vec<HttpRequest> {
        std::mem::take(&mut *self.log.lock().unwrap())
    }
}

impl Transport for Fake {
    fn send(&self, req: HttpRequest) -> Result<HttpResponse, TransportError> {
        let out = (self.respond.lock().unwrap())(&req);
        self.log.lock().unwrap().push(req);
        out
    }
}

fn resp(status: u16, body: &str) -> Result<HttpResponse, TransportError> {
    Ok(HttpResponse { status, retry_after: None, body: body.as_bytes().to_vec() })
}

fn server_ok(req: &HttpRequest) -> Result<HttpResponse, TransportError> {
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

fn net_down(_: &HttpRequest) -> Result<HttpResponse, TransportError> {
    Err(TransportError::Unreachable("connection refused".into()))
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
        consent_version: None,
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
    for _ in 0..12 {
        let s = q.process(&fake, &cfg, now);
        assert_eq!(s.retry, 1, "the pass stops at the first network failure");
        assert_eq!(fake.take().len(), 1);
        let next = q.not_before();
        waits.push(next - now);
        // Nothing is tried before next_try.
        q.process(&fake, &cfg, next - 1);
        assert!(fake.take().is_empty());
        now = next;
    }
    assert_eq!(waits, [60, 120, 240, 480, 960, 1920, 3600, 3600, 3600, 3600, 3600, 3600]);
    assert_eq!(q.items().len(), 20, "the queue stays within its caps while offline");
    assert!(q.items().iter().all(|(_, s)| s.attempts == 0), "an unreachable server never counts toward the attempt cap");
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
    assert_eq!(reqs[1].timeout, Some(put_timeout(size)), "the PUT's timeout scales with its size");
    assert_eq!(reqs[0].timeout, None, "API calls use the client's 20 s timeout");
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
    assert_eq!(q.delete_my_data(&fake, BASE, T0), DeleteOutcome::Deleted);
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
    assert_eq!(q.delete_my_data(&fake, BASE, T0), DeleteOutcome::Queued);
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

/// 500 for requests whose body mentions `marker` (create of that report), else a working server.
fn fail_marked(marker: &'static str) -> impl Fn(&HttpRequest) -> Result<HttpResponse, TransportError> + Send + Sync {
    move |req| {
        if req.method == Method::Post && String::from_utf8_lossy(&req.body).contains(marker) {
            resp(500, "")
        } else {
            server_ok(req)
        }
    }
}

#[test]
fn http_failure_backs_off_that_item_and_continues() {
    let root = tmp_root("item backoff");
    let q = Queue::new(&root);
    let cfg = consented(&root);
    let fake = Fake::ok();
    for (n, marker) in [(1u32, "stuck-report"), (2, "fine-report")] {
        let p = write_report(&q, n, &manifest(marker, "1.0.0"), 0);
        q.enqueue(&p, false, T0 + n as u64).unwrap();
    }
    fake.set(fail_marked("stuck-report"));
    let s = q.process(&fake, &cfg, T0 + 10);
    assert_eq!((s.sent, s.retry), (1, 1), "the later report is not blocked");
    let items = q.items();
    assert_eq!(items.len(), 1);
    assert_eq!((items[0].1.attempts, items[0].1.next_try), (1, T0 + 10 + 60));
    assert_eq!(q.not_before(), 0, "an HTTP failure does not pause the whole queue");
}

#[test]
fn report_dropped_after_attempt_cap() {
    let root = tmp_root("attempt cap");
    let q = Queue::new(&root);
    let cfg = consented(&root);
    let fake = Fake::ok();
    fake.set(fail_marked("always-500"));
    let p = write_report(&q, 1, &manifest("always-500", "1.0.0"), 0);
    q.enqueue(&p, false, T0).unwrap();
    let mut now = T0;
    for attempt in 1..=MAX_ATTEMPTS {
        let s = q.process(&fake, &cfg, now);
        if attempt < MAX_ATTEMPTS {
            assert_eq!(s.retry, 1, "attempt {attempt}");
            now = q.items()[0].1.next_try;
        } else {
            assert_eq!(s.dropped, 1, "dropped at attempt {attempt}");
        }
    }
    assert_eq!(MAX_ATTEMPTS, 10);
    assert!(q.items().is_empty());
}

#[test]
fn delete_during_upload_sends_no_complete() {
    let root = tmp_root("delete mid upload");
    let q = Queue::new(&root);
    let cfg = consented(&root);
    let old = identity::load(&root).unwrap();
    let p = write_report(&q, 1, &manifest("mid", "1.0.0"), 0);
    q.enqueue(&p, false, T0).unwrap();
    let fake = Fake::ok();
    let q2 = q.clone();
    fake.set(move |req| {
        if req.method == Method::Put {
            // The user presses Delete my data while the bundle uploads.
            assert_eq!(q2.delete_my_data(&Fake::ok(), BASE, T0), DeleteOutcome::Deleted);
        }
        server_ok(req)
    });
    let s = q.process(&fake, &cfg, T0);
    assert_eq!(s, PassSummary::default());
    let reqs = fake.take();
    assert_eq!(reqs.iter().map(|r| r.method).collect::<Vec<_>>(), [Method::Post, Method::Put], "no complete for the old id");
    assert_eq!(q.last_sent(), None, "nothing written back");
    assert!(q.items().is_empty());
    assert!(!q.reports_dir().join("sent.json").exists(), "no ledger entry");
    assert_ne!(identity::load(&root).unwrap().install_id, old.install_id);
}

#[test]
fn stale_build_is_dropped_after_clear() {
    let root = tmp_root("stale build");
    let q = Queue::new(&root);
    let gen = q.generation();
    // Diagnostics turned off while the report was being built.
    q.clear();
    let p = write_report(&q, 1, &manifest("late", "1.0.0"), 0);
    assert!(!q.enqueue_built(&p, gen, T0).unwrap());
    assert!(!p.exists(), "the zip is removed");
    assert!(q.items().is_empty());
    // Unchanged generation: queued.
    let p = write_report(&q, 2, &manifest("ok", "1.0.0"), 0);
    assert!(q.enqueue_built(&p, q.generation(), T0).unwrap());
    assert_eq!(q.items().len(), 1);
}

fn files_containing(dir: &Path, needle: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else { return out };
    for p in rd.flatten().map(|e| e.path()) {
        if p.is_dir() {
            out.extend(files_containing(&p, needle));
        } else if String::from_utf8_lossy(&std::fs::read(&p).unwrap_or_default()).contains(needle) {
            out.push(p);
        }
    }
    out
}

#[test]
fn pending_delete_backs_off_and_keeps_secrets_out_of_reports() {
    let root = tmp_root("pending delete");
    let q = Queue::new(&root);
    consented(&root);
    let old = identity::load(&root).unwrap();
    let p = write_report(&q, 1, &manifest("x", "1.0.0"), 0);
    q.enqueue(&p, false, T0).unwrap();
    let fake = Fake::ok();
    fake.set(net_down);
    assert_eq!(q.delete_my_data(&fake, BASE, T0), DeleteOutcome::Queued);
    fake.take();
    assert!(files_containing(&q.reports_dir(), &old.install_secret).is_empty(), "the reports folder may be shared");
    assert!(!files_containing(&root, &old.install_secret).is_empty(), "the delete is remembered");

    let off = UploadConfig { consent: false, endpoint: BASE.into() };
    let mut now = T0;
    let mut waits = Vec::new();
    for _ in 0..4 {
        let next = q.next_delete_try().expect("a delete is pending");
        waits.push(next - now);
        q.process(&fake, &off, next - 1);
        assert!(fake.take().is_empty(), "no retry before its backoff");
        q.process(&fake, &off, next);
        assert_eq!(fake.take().len(), 1);
        now = next;
    }
    assert_eq!(waits, [60, 120, 240, 480]);
    fake.set(server_ok);
    q.process(&fake, &off, q.next_delete_try().unwrap());
    assert_eq!(fake.take()[0].url, format!("{BASE}/v1/installs/{}", old.install_id));
    assert_eq!(q.next_delete_try(), None);
}

#[test]
fn unparsable_sidecar_is_readopted() {
    let root = tmp_root("bad sidecar");
    let q = Queue::new(&root);
    let cfg = consented(&root);
    let p = write_report(&q, 1, &manifest("e", "1.0.0"), 0);
    std::fs::write(p.with_extension("json"), b"{ not json").unwrap();
    let fake = Fake::ok();
    assert_eq!(q.process(&fake, &cfg, T0).sent, 1);
    assert!(q.items().is_empty());
}

#[test]
fn delete_and_consent_off_clear_previews() {
    let root = tmp_root("previews cleared");
    let q = Queue::new(&root);
    consented(&root);
    for clear_with_delete in [false, true] {
        std::fs::create_dir_all(q.preview_dir()).unwrap();
        let preview = q.preview_dir().join("report-1-x.zip");
        std::fs::write(&preview, b"zip").unwrap();
        if clear_with_delete {
            q.delete_my_data(&Fake::ok(), BASE, T0);
        } else {
            q.clear();
        }
        assert!(!preview.exists(), "delete={clear_with_delete}");
    }
}

#[test]
fn identity_created_by_pass_when_consented() {
    let root = tmp_root("identity retry");
    let q = Queue::new(&root);
    let p = write_report(&q, 1, &manifest("e", "1.0.0"), 0);
    q.enqueue(&p, false, T0).unwrap();
    let fake = Fake::ok();
    let off = UploadConfig { consent: false, endpoint: BASE.into() };
    q.process(&fake, &off, T0);
    assert!(identity::load(&root).is_none(), "never created without consent");
    let on = UploadConfig { consent: true, endpoint: BASE.into() };
    assert_eq!(q.process(&fake, &on, T0).sent, 1);
    assert!(identity::load(&root).is_some());
}

#[test]
fn build_ticket_takes_generation_before_consent() {
    let root = tmp_root("ticket");
    let q = Queue::new(&root);
    let cfg = |consent: bool| UploadConfig { consent, endpoint: BASE.into() };
    assert_eq!(q.build_ticket(|| cfg(false)), None);
    assert_eq!(q.build_ticket(|| cfg(true)), Some(q.generation()));
    // Consent turned off right after it was read as on: the clear bumps the
    // generation, so the build that follows is discarded.
    let q2 = q.clone();
    let ticket = q.build_ticket(|| {
        q2.clear();
        cfg(true)
    });
    let ticket = ticket.expect("consent was on when read");
    let p = write_report(&q, 1, &manifest("raced", "1.0.0"), 0);
    assert!(!q.enqueue_built(&p, ticket, T0).unwrap());
    assert!(q.items().is_empty());
}

fn is_complete(req: &HttpRequest) -> bool {
    req.method == Method::Post && req.url.ends_with("/complete")
}

fn is_create(req: &HttpRequest) -> bool {
    req.method == Method::Post && req.url == format!("{BASE}/v1/reports")
}

/// `status` for every complete, a working server otherwise.
fn complete_answers(status: u16) -> impl Fn(&HttpRequest) -> Result<HttpResponse, TransportError> + Send + Sync {
    move |req| {
        if is_complete(req) {
            resp(status, r#"{"code":"x","message":"m","retry_after_s":60}"#)
        } else {
            server_ok(req)
        }
    }
}

#[test]
fn complete_429_then_retry_completes_without_re_uploading() {
    let root = tmp_root("complete 429");
    let q = Queue::new(&root);
    let cfg = consented(&root);
    let fake = Fake::ok();
    let p = write_report(&q, 1, &manifest("complete-429", "1.0.0"), 0);
    q.enqueue(&p, false, T0).unwrap();
    fake.set(complete_answers(429));
    let s = q.process(&fake, &cfg, T0);
    assert_eq!(s.sent, 0);
    let first = fake.take();
    assert_eq!(first.iter().filter(|r| is_create(r)).count(), 1);
    assert_eq!(first.iter().filter(|r| r.method == Method::Put).count(), 1);
    let side = &q.items()[0].1;
    assert_eq!(side.report_id.as_deref(), Some("rep-1"), "the created report id is kept");

    // The next attempt (after retry_after) only completes.
    fake.set(server_ok);
    let s = q.process(&fake, &cfg, T0 + 60);
    assert_eq!(s.sent, 1);
    let second = fake.take();
    assert_eq!(second.len(), 1, "{:?}", second.iter().map(|r| &r.url).collect::<Vec<_>>());
    assert!(is_complete(&second[0]));
    assert!(second[0].url.contains("rep-1"));
    assert!(q.items().is_empty());
}

/// Queue report `n` and make a pass whose complete gets 429: it keeps a stored report id.
fn queue_with_stored_id(q: &Queue, fake: &Fake, cfg: &UploadConfig, n: u32) {
    let p = write_report(q, n, &manifest(&format!("stored {n}"), "1.0.0"), 0);
    q.enqueue(&p, false, T0).unwrap();
    fake.set(complete_answers(429));
    q.process(fake, cfg, T0);
    fake.take();
    assert!(q.items()[0].1.report_id.is_some());
}

#[test]
fn stale_or_unknown_report_id_falls_back_to_a_fresh_create() {
    // The server no longer has the report (404) or its upload (400): a fresh create in the same pass.
    for status in [404u16, 400] {
        let root = tmp_root(&format!("complete fallback {status}"));
        let q = Queue::new(&root);
        let cfg = consented(&root);
        let fake = Fake::ok();
        queue_with_stored_id(&q, &fake, &cfg, 1);
        let completes = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let c = completes.clone();
        fake.set(move |req| {
            if is_complete(req) && c.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                resp(status, r#"{"code":"x","message":"m"}"#)
            } else {
                server_ok(req)
            }
        });
        let s = q.process(&fake, &cfg, T0 + 60);
        let reqs = fake.take();
        assert_eq!(s.sent, 1, "{status}");
        let kinds: Vec<&str> = reqs
            .iter()
            .map(|r| if is_complete(r) { "complete" } else if is_create(r) { "create" } else { "put" })
            .collect();
        assert_eq!(kinds, ["complete", "create", "put", "complete"], "{status}");
        assert!(q.items().is_empty());
    }

    // Past the 10-minute upload window the stored id is not used.
    let root = tmp_root("complete expired");
    let q = Queue::new(&root);
    let cfg = consented(&root);
    let fake = Fake::ok();
    queue_with_stored_id(&q, &fake, &cfg, 1);
    fake.set(server_ok);
    assert_eq!(q.process(&fake, &cfg, T0 + 601).sent, 1);
    let reqs = fake.take();
    assert!(is_create(&reqs[0]), "expired id: a fresh create first");
}

#[test]
fn repeated_429s_are_capped_per_report() {
    let root = tmp_root("429 cap");
    let q = Queue::new(&root);
    let cfg = consented(&root);
    let fake = Fake::ok();
    fake.set(|_| resp(429, r#"{"code":"rate","message":"slow down","retry_after_s":60}"#));
    let p = write_report(&q, 1, &manifest("always-429", "1.0.0"), 0);
    q.enqueue(&p, false, T0).unwrap();
    let mut now = T0;
    let mut passes = 0;
    while !q.items().is_empty() {
        passes += 1;
        assert!(passes <= MAX_RATE_LIMITED, "never dropped");
        q.process(&fake, &cfg, now);
        now = q.not_before();
    }
    assert_eq!(passes, MAX_RATE_LIMITED);
    assert_eq!(MAX_RATE_LIMITED, 10);
}

#[test]
fn no_automatic_reports_in_a_build_that_cannot_send() {
    let root = tmp_root("ticket no endpoint");
    let q = Queue::new(&root);
    for endpoint in ["", "   ", "http://diag.example"] {
        let cfg = UploadConfig { consent: true, endpoint: endpoint.into() };
        assert_eq!(q.build_ticket(|| cfg), None, "{endpoint:?}");
    }
}

#[test]
fn purge_below_consent_version_keeps_current_and_manual() {
    let root = tmp_root("purge consent");
    let q = Queue::new(&root);
    let mk = |n: u32, v: Option<u32>, manual: bool| {
        let mut m = manifest(&format!("e{n}"), "1.0.0");
        m.consent_version = v;
        let p = write_report(&q, n, &m, 0);
        q.enqueue(&p, manual, T0 + n as u64).unwrap();
    };
    mk(1, None, false);
    mk(2, Some(1), false);
    mk(3, Some(2), false);
    mk(4, None, true);
    assert_eq!(q.purge_below_consent(2), 2);
    let left: Vec<String> = q.items().iter().map(|(z, _)| file_name(z)).collect();
    assert_eq!(left.len(), 2, "{left:?}");
    assert!(left[0].ends_with("0003.zip") && left[1].ends_with("0004.zip"), "{left:?}");
}

#[test]
fn accept_consent_purges_stale_reports_before_storing() {
    let root = tmp_root("accept order");
    let q = Queue::new(&root);
    let p = write_report(&q, 1, &manifest("old", "1.0.0"), 0); // consent_version None
    q.enqueue(&p, false, T0).unwrap();
    // The moment the consent is stored an upload pass may run: nothing stale may be queued then.
    let seen_at_store = q.accept_consent(2, || q.items().len());
    assert_eq!(seen_at_store, 0, "stale report still queued when the consent was recorded");
}
