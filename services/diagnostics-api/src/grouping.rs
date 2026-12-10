//! Grouping: reports with the same server-computed fingerprint form a group.
//!
//! Counts are derived, never incremented blindly: [`refresh_counts`] recomputes a group's
//! `report_count` (completed reports plus seen-again occurrences), `install_count` and
//! `last_seen` from the rows, so deletes and reaps keep them right.

use cliplite_diag::{FingerprintInputs, FpsBucket, GpuVendor, TriggerKind, FINGERPRINT_VERSION};
use sqlx::PgConnection;

/// The fingerprint version and hash for these inputs. Always computed here, from the
/// manifest's inputs; a client-supplied fingerprint is never used for grouping.
pub fn server_fingerprint(inputs: &FingerprintInputs) -> (i32, String) {
    (FINGERPRINT_VERSION as i32, cliplite_diag::fingerprint(inputs))
}

/// `v<digits>:<64 lowercase hex>`.
pub fn is_valid_fingerprint(fp: &str) -> bool {
    let Some((v, hash)) = fp.split_once(':') else { return false };
    let Some(n) = v.strip_prefix('v') else { return false };
    !n.is_empty() && n.len() <= 4 && n.bytes().all(|b| b.is_ascii_digit()) && crate::auth::is_valid_hash(hash)
}

/// A short human title for a new group, e.g.
/// `Low fps (25-50%) · nvidia · h264_nvenc · ddagrab`.
pub fn title(i: &FingerprintInputs) -> String {
    const MAX_CHARS: usize = 200;
    let trigger = match i.trigger {
        TriggerKind::LowFps => "Low fps",
        TriggerKind::Stalls => "Stalls",
        TriggerKind::RestartStorm => "Engine restarts",
        TriggerKind::Crash => "Crash",
        TriggerKind::SaveFailed => "Save failed",
        TriggerKind::RepeatedFailure => "Repeated failure",
        TriggerKind::Manual => "Manual report",
    };
    let bucket = match i.fps_bucket {
        FpsBucket::Ok => "",
        FpsBucket::B50_80 => " (50-80%)",
        FpsBucket::B25_50 => " (25-50%)",
        FpsBucket::Lt25 => " (<25%)",
    };
    let vendor = match i.gpu_vendor {
        GpuVendor::Nvidia => "nvidia",
        GpuVendor::Amd => "amd",
        GpuVendor::Intel => "intel",
        GpuVendor::Other => "other gpu",
    };
    let hybrid = if i.hybrid { " (hybrid)" } else { "" };
    let encoder = i.encoder.trim().to_lowercase();
    let source = i.capture_source.trim().to_lowercase();
    let mut t = format!("{trigger}{bucket} · {vendor}{hybrid} · {encoder} · {source}");
    if let Some(tpl) = i.error_template.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        t.push_str(": ");
        t.push_str(tpl);
    }
    if t.chars().count() > MAX_CHARS {
        t = t.chars().take(MAX_CHARS - 1).collect::<String>() + "…";
    }
    t
}

/// Inserts the group if new (or bumps nothing if it exists); returns its id.
/// The title of a group whose every report and seen-again row was deleted by its
/// install's owner ("Delete my data"): the old title came from their scrubbed error
/// text. A later report for the same fingerprint brings a title back.
pub const DELETED_TITLE: &str = "(reports deleted)";

pub async fn upsert_group(
    conn: &mut PgConnection,
    fp_version: i32,
    fingerprint: &str,
    title: &str,
) -> sqlx::Result<i64> {
    sqlx::query_scalar(
        "INSERT INTO groups (fp_version, fingerprint, title) VALUES ($1, $2, $3)
         ON CONFLICT (fp_version, fingerprint) DO UPDATE
             SET title = CASE WHEN groups.title = $4 THEN EXCLUDED.title ELSE groups.title END
         RETURNING id",
    )
    .bind(fp_version)
    .bind(fingerprint)
    .bind(title)
    .bind(DELETED_TITLE)
    .fetch_one(conn)
    .await
}

/// Replaces the title of each of `groups` that has no report (in any state) and no
/// seen-again row left with [`DELETED_TITLE`] (the reaper later drops it unless the
/// owner triaged it).
pub async fn clear_empty_titles(conn: &mut PgConnection, groups: &[i64]) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE groups g SET title = $2
         WHERE g.id = ANY($1)
           AND NOT EXISTS (SELECT 1 FROM reports r WHERE r.group_id = g.id)
           AND NOT EXISTS (SELECT 1 FROM report_seen s WHERE s.fingerprint = g.fingerprint)",
    )
    .bind(groups)
    .bind(DELETED_TITLE)
    .execute(conn)
    .await?;
    Ok(())
}

/// Recomputes a group's counts and `last_seen` from its rows.
pub async fn refresh_counts(conn: &mut PgConnection, group_id: i64) -> sqlx::Result<()> {
    sqlx::query(
        "WITH g AS (SELECT id, fingerprint FROM groups WHERE id = $1),
              done AS (SELECT r.install_id, r.completed_at FROM reports r, g
                       WHERE r.group_id = g.id AND r.state <> 'pending'),
              seen AS (SELECT s.install_id, s.count, s.last_seen FROM report_seen s, g
                       WHERE s.fingerprint = g.fingerprint)
         UPDATE groups SET
             report_count = (SELECT count(*) FROM done) + (SELECT coalesce(sum(count), 0) FROM seen),
             install_count = (SELECT count(*) FROM (SELECT install_id FROM done UNION SELECT install_id FROM seen) u),
             last_seen = greatest(groups.first_seen,
                                  (SELECT max(completed_at) FROM done),
                                  (SELECT max(last_seen) FROM seen))
         WHERE id = $1",
    )
    .bind(group_id)
    .execute(conn)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inputs() -> FingerprintInputs {
        FingerprintInputs {
            trigger: TriggerKind::LowFps,
            fps_bucket: FpsBucket::B25_50,
            gpu_vendor: GpuVendor::Nvidia,
            hybrid: false,
            encoder: "h264_nvenc".into(),
            capture_source: "ddagrab".into(),
            error_template: None,
        }
    }

    #[test]
    fn title_reads_well() {
        assert_eq!(title(&inputs()), "Low fps (25-50%) · nvidia · h264_nvenc · ddagrab");
        let mut i = inputs();
        i.trigger = TriggerKind::SaveFailed;
        i.fps_bucket = FpsBucket::Ok;
        i.hybrid = true;
        i.error_template = Some("ffmpeg exited with code <n> writing <path>".into());
        assert_eq!(
            title(&i),
            "Save failed · nvidia (hybrid) · h264_nvenc · ddagrab: ffmpeg exited with code <n> writing <path>"
        );
    }

    #[test]
    fn title_is_bounded() {
        let mut i = inputs();
        i.error_template = Some("é".repeat(500));
        assert!(title(&i).chars().count() <= 200);
    }

    #[test]
    fn fingerprint_format() {
        let (v, fp) = server_fingerprint(&inputs());
        assert_eq!(v, 1);
        assert!(is_valid_fingerprint(&fp), "{fp}");
        assert!(!is_valid_fingerprint("v1:abc"));
        assert!(!is_valid_fingerprint(&format!("x1:{}", "a".repeat(64))));
        assert!(!is_valid_fingerprint(&fp.to_uppercase()));
    }
}
