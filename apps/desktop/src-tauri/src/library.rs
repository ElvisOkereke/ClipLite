/// SQLite clip library.
///
/// Every query takes a `&Connection` so tests can run against a temp or
/// in-memory database; the app opens its real file with [`open`].
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use anyhow::Result;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Clip {
    pub id: i64,
    pub filename: String,
    pub filepath: String,
    pub duration_s: f64,
    pub width: i64,
    pub height: i64,
    pub fps: f64,
    pub filesize_b: i64,
    pub format: String,
    pub created_at: String,
    pub tags: String,
    pub thumbnail: String,
    /// `"replay"`, `"recording"` or `"export"`.
    pub kind: String,
    /// Display name of the app that was in front when the clip was taken.
    pub app: Option<String>,
    /// Title the user typed when renaming.
    pub title: Option<String>,
    pub favorite: bool,
    /// The file no longer exists. Computed when the row is read, never stored.
    pub missing: bool,
}

/// Disk use of one folder that holds clips.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FolderUsage {
    pub folder: String,
    pub clips_bytes: u64,
    pub clip_count: u32,
    pub free_bytes: Option<u64>,
}

fn db_path() -> PathBuf {
    crate::settings::app_dir().join("library.db")
}

/// Open the app's library database.
pub fn open() -> Result<Connection> {
    Ok(Connection::open(db_path())?)
}

pub fn init_db() -> Result<()> {
    let path = db_path();
    std::fs::create_dir_all(path.parent().unwrap())?;
    let conn = Connection::open(&path)?;
    create_schema(&conn)
}

/// Create the v1 table if needed, then bring it up to the current schema.
pub fn create_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch("
        CREATE TABLE IF NOT EXISTS clips (
            id          INTEGER PRIMARY KEY AUTOINCREMENT,
            filename    TEXT NOT NULL,
            filepath    TEXT NOT NULL UNIQUE,
            duration_s  REAL DEFAULT 0,
            width       INTEGER DEFAULT 0,
            height      INTEGER DEFAULT 0,
            fps         REAL DEFAULT 0,
            filesize_b  INTEGER DEFAULT 0,
            format      TEXT DEFAULT '',
            created_at  TEXT DEFAULT (datetime('now')),
            tags        TEXT DEFAULT '',
            thumbnail   TEXT DEFAULT ''
        );
        CREATE INDEX IF NOT EXISTS idx_clips_created ON clips(created_at DESC);
    ")?;
    migrate(conn)
}

/// Schema v2: add `kind`, `app`, `title` and `favorite` where missing, then
/// fill `kind` from the filename for rows that have none. Safe to run again.
pub fn migrate(conn: &Connection) -> Result<()> {
    let cols: Vec<String> = conn
        .prepare("PRAGMA table_info(clips)")?
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<rusqlite::Result<_>>()?;
    let tx = conn.unchecked_transaction()?;
    for (name, decl) in [
        ("kind", "kind TEXT"),
        ("app", "app TEXT"),
        ("title", "title TEXT"),
        ("favorite", "favorite INTEGER DEFAULT 0"),
    ] {
        if !cols.iter().any(|c| c.eq_ignore_ascii_case(name)) {
            tx.execute_batch(&format!("ALTER TABLE clips ADD COLUMN {decl}"))?;
        }
    }
    let pending: Vec<(i64, String)> = tx
        .prepare("SELECT id, filename FROM clips WHERE kind IS NULL OR kind = ''")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (id, filename) in pending {
        tx.execute("UPDATE clips SET kind = ?1 WHERE id = ?2", params![infer_kind(&filename), id])?;
    }
    tx.commit()?;
    Ok(())
}

/// Kind of a clip saved before schema v2: `replay_…` files are replays.
pub fn infer_kind(filename: &str) -> &'static str {
    let is_replay = filename
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("replay_"));
    if is_replay { "replay" } else { "recording" }
}

const COLUMNS: &str = "id, filename, filepath, duration_s, width, height, fps, filesize_b, \
                       format, created_at, tags, thumbnail, kind, app, title, favorite";

/// All clips, newest first, with `missing` set from the file system.
/// `search` (optional) matches filename, tags, title or app.
pub fn query_clips(conn: &Connection, search: &str) -> Result<Vec<Clip>> {
    let order = "ORDER BY created_at DESC, id DESC";
    let clips = if search.is_empty() {
        let mut stmt = conn.prepare(&format!("SELECT {COLUMNS} FROM clips {order}"))?;
        let rows = stmt.query_map([], row_to_clip)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    } else {
        let mut stmt = conn.prepare(&format!(
            "SELECT {COLUMNS} FROM clips WHERE filename LIKE ?1 OR tags LIKE ?1 \
             OR title LIKE ?1 OR app LIKE ?1 {order}"))?;
        let rows = stmt.query_map(params![format!("%{search}%")], row_to_clip)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    Ok(clips)
}

pub fn get_all_clips(search: &str) -> Result<Vec<Clip>> {
    query_clips(&open()?, search)
}

pub fn get_clip(conn: &Connection, clip_id: i64) -> Result<Clip> {
    Ok(conn.query_row(&format!("SELECT {COLUMNS} FROM clips WHERE id = ?1"), params![clip_id], row_to_clip)?)
}

/// Add a clip row (or return the existing row for that path).
pub fn insert_clip(
    conn: &Connection, filepath: &str, meta: &ClipMeta,
    kind: &str, app: Option<&str>, title: Option<&str>,
) -> Result<Clip> {
    let filename = Path::new(filepath)
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();

    conn.execute(
        "INSERT OR IGNORE INTO clips (filename, filepath, duration_s, width, height, fps, filesize_b, format,
                                      kind, app, title, favorite)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 0)",
        params![filename, filepath, meta.duration_s, meta.width, meta.height,
                meta.fps, meta.filesize_b, meta.format, kind, app, title],
    )?;

    let id: i64 = conn.query_row(
        "SELECT id FROM clips WHERE filepath = ?1", params![filepath], |r| r.get(0))?;
    get_clip(conn, id)
}

pub fn add_clip_to_db(
    filepath: &str, meta: &ClipMeta, kind: &str, app: Option<&str>, title: Option<&str>,
) -> Result<Clip> {
    insert_clip(&open()?, filepath, meta, kind, app, title)
}

pub fn update_thumbnail(conn: &Connection, clip_id: i64, thumb_path: &str) -> Result<()> {
    conn.execute("UPDATE clips SET thumbnail = ?1 WHERE id = ?2", params![thumb_path, clip_id])?;
    Ok(())
}

pub fn update_tags(conn: &Connection, clip_id: i64, tags: &str) -> Result<()> {
    conn.execute("UPDATE clips SET tags = ?1 WHERE id = ?2", params![tags, clip_id])?;
    Ok(())
}

pub fn set_favorite(conn: &Connection, clip_id: i64, favorite: bool) -> Result<()> {
    let n = conn.execute("UPDATE clips SET favorite = ?1 WHERE id = ?2", params![favorite as i64, clip_id])?;
    anyhow::ensure!(n == 1, "clip {clip_id} not found");
    Ok(())
}

/// Record a rename: new file name and path, plus the typed title.
pub fn update_name(conn: &Connection, clip_id: i64, filename: &str, filepath: &str, title: Option<&str>) -> Result<()> {
    let n = conn.execute(
        "UPDATE clips SET filename = ?1, filepath = ?2, title = ?3 WHERE id = ?4",
        params![filename, filepath, title, clip_id],
    )?;
    anyhow::ensure!(n == 1, "clip {clip_id} not found");
    Ok(())
}

/// A row other than `except_id` already uses `path` (compared without case,
/// as Windows does; SQLite's NOCASE folds ASCII letters only).
pub fn path_taken(conn: &Connection, path: &Path, except_id: Option<i64>) -> Result<bool> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM clips WHERE filepath = ?1 COLLATE NOCASE AND id IS NOT ?2",
        params![path.to_string_lossy(), except_id],
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

pub fn delete_row(conn: &Connection, clip_id: i64) -> Result<()> {
    conn.execute("DELETE FROM clips WHERE id = ?1", params![clip_id])?;
    Ok(())
}

/// Bytes used by clips in each folder that holds clips (the clips' actual
/// parent directories, no folder scan), biggest first. Files that no longer
/// exist are skipped. `free` gives a folder's drive free space.
pub fn storage_summary(conn: &Connection, free: impl Fn(&Path) -> Option<u64>) -> Result<Vec<FolderUsage>> {
    let paths: Vec<String> = conn
        .prepare("SELECT filepath FROM clips")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut by_folder: HashMap<PathBuf, (u64, u32)> = HashMap::new();
    for p in paths {
        let path = Path::new(&p);
        let Ok(md) = std::fs::metadata(path) else { continue };
        if !md.is_file() { continue; }
        let Some(parent) = path.parent() else { continue };
        let e = by_folder.entry(parent.to_path_buf()).or_default();
        e.0 += md.len();
        e.1 += 1;
    }
    let mut out: Vec<FolderUsage> = by_folder
        .into_iter()
        .map(|(dir, (bytes, count))| FolderUsage {
            folder: dir.to_string_lossy().into_owned(),
            clips_bytes: bytes,
            clip_count: count,
            free_bytes: free(&dir),
        })
        .collect();
    out.sort_by(|a, b| b.clips_bytes.cmp(&a.clips_bytes).then_with(|| a.folder.cmp(&b.folder)));
    Ok(out)
}

#[derive(Debug, Deserialize)]
pub struct ClipMeta {
    pub duration_s: f64,
    pub width: i64,
    pub height: i64,
    pub fps: f64,
    pub filesize_b: i64,
    pub format: String,
}

fn row_to_clip(row: &rusqlite::Row) -> rusqlite::Result<Clip> {
    let filepath: String = row.get(2)?;
    let missing = !Path::new(&filepath).exists();
    let filename: String = row.get(1)?;
    let kind = row
        .get::<_, Option<String>>(12)?
        .filter(|k| !k.is_empty())
        .unwrap_or_else(|| infer_kind(&filename).to_string());
    Ok(Clip {
        id: row.get(0)?,
        filename,
        filepath,
        duration_s: row.get::<_, f64>(3).unwrap_or(0.0),
        width: row.get::<_, i64>(4).unwrap_or(0),
        height: row.get::<_, i64>(5).unwrap_or(0),
        fps: row.get::<_, f64>(6).unwrap_or(0.0),
        filesize_b: row.get::<_, i64>(7).unwrap_or(0),
        format: row.get::<_, String>(8).unwrap_or_default(),
        created_at: row.get::<_, String>(9).unwrap_or_default(),
        tags: row.get::<_, String>(10).unwrap_or_default(),
        thumbnail: row.get::<_, String>(11).unwrap_or_default(),
        kind,
        app: row.get::<_, Option<String>>(13).unwrap_or(None),
        title: row.get::<_, Option<String>>(14).unwrap_or(None),
        favorite: row.get::<_, Option<i64>>(15).unwrap_or(None).unwrap_or(0) != 0,
        missing,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    /// The `clips` table exactly as it was before schema v2.
    const OLD_SCHEMA: &str = "
        CREATE TABLE IF NOT EXISTS clips (
            id          INTEGER PRIMARY KEY AUTOINCREMENT,
            filename    TEXT NOT NULL,
            filepath    TEXT NOT NULL UNIQUE,
            duration_s  REAL DEFAULT 0,
            width       INTEGER DEFAULT 0,
            height      INTEGER DEFAULT 0,
            fps         REAL DEFAULT 0,
            filesize_b  INTEGER DEFAULT 0,
            format      TEXT DEFAULT '',
            created_at  TEXT DEFAULT (datetime('now')),
            tags        TEXT DEFAULT '',
            thumbnail   TEXT DEFAULT ''
        );
        CREATE INDEX IF NOT EXISTS idx_clips_created ON clips(created_at DESC);
    ";

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("cliplite lib {name} {}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn meta(size: i64) -> ClipMeta {
        ClipMeta { duration_s: 1.0, width: 1920, height: 1080, fps: 60.0, filesize_b: size, format: "mp4".into() }
    }

    fn mem_db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        create_schema(&conn).unwrap();
        conn
    }

    #[test]
    fn infer_kind_from_filename() {
        assert_eq!(infer_kind("replay_2026.mp4"), "replay");
        assert_eq!(infer_kind("REPLAY_x.mp4"), "replay");
        assert_eq!(infer_kind("recording_x.mp4"), "recording");
        assert_eq!(infer_kind("foo.mp4"), "recording");
        assert_eq!(infer_kind("myreplay_x.mp4"), "recording");
    }

    #[test]
    fn migrates_old_schema_idempotently() {
        let dir = temp_dir("migrate");
        let db = dir.join("library.db");
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch(OLD_SCHEMA).unwrap();
            conn.execute(r"INSERT INTO clips (filename, filepath) VALUES ('replay_a.mp4', 'C:\c\replay_a.mp4')", []).unwrap();
            conn.execute(r"INSERT INTO clips (filename, filepath) VALUES ('rec_b.mp4', 'C:\c\rec_b.mp4')", []).unwrap();
        }
        for _ in 0..2 {
            let conn = Connection::open(&db).unwrap();
            migrate(&conn).unwrap();
        }
        let conn = Connection::open(&db).unwrap();
        let rows: Vec<(String, Option<String>, i64, Option<String>, Option<String>)> = conn
            .prepare("SELECT filename, kind, favorite, app, title FROM clips ORDER BY id").unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))).unwrap()
            .map(|r| r.unwrap()).collect();
        assert_eq!(rows, vec![
            ("replay_a.mp4".into(), Some("replay".into()), 0, None, None),
            ("rec_b.mp4".into(), Some("recording".into()), 0, None, None),
        ]);
        // Each column exists exactly once.
        let cols: Vec<String> = conn.prepare("PRAGMA table_info(clips)").unwrap()
            .query_map([], |r| r.get::<_, String>(1)).unwrap().map(|r| r.unwrap()).collect();
        for c in ["kind", "app", "title", "favorite"] {
            assert_eq!(cols.iter().filter(|x| *x == c).count(), 1, "{c}");
        }
        // The old rows read back as clips.
        let clips = query_clips(&conn, "").unwrap();
        assert_eq!(clips.len(), 2);
        drop(conn);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn insert_sets_kind_app_title() {
        let conn = mem_db();
        let c = insert_clip(&conn, r"C:\c\x.mp4", &meta(5), "export", Some("Valorant"), Some("x (trim)")).unwrap();
        assert_eq!(c.kind, "export");
        assert_eq!(c.app.as_deref(), Some("Valorant"));
        assert_eq!(c.title.as_deref(), Some("x (trim)"));
        assert!(!c.favorite);
        assert_eq!(c.filename, "x.mp4");
    }

    #[test]
    fn get_clips_marks_missing() {
        let dir = temp_dir("missing");
        let present = dir.join("present.mp4");
        let gone = dir.join("gone.mp4");
        std::fs::write(&present, b"x").unwrap();
        std::fs::write(&gone, b"x").unwrap();
        let conn = mem_db();
        insert_clip(&conn, &present.to_string_lossy(), &meta(1), "recording", None, None).unwrap();
        insert_clip(&conn, &gone.to_string_lossy(), &meta(1), "replay", None, None).unwrap();
        std::fs::remove_file(&gone).unwrap();

        let clips = query_clips(&conn, "").unwrap();
        assert_eq!(clips.len(), 2);
        // Newest first: the second insert comes back first.
        assert_eq!(clips[0].filename, "gone.mp4");
        assert!(clips[0].missing);
        assert_eq!(clips[1].filename, "present.mp4");
        assert!(!clips[1].missing);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn favorite_and_rename_update_the_row() {
        let conn = mem_db();
        let c = insert_clip(&conn, r"C:\c\x.mp4", &meta(5), "replay", None, None).unwrap();
        set_favorite(&conn, c.id, true).unwrap();
        assert!(get_clip(&conn, c.id).unwrap().favorite);
        set_favorite(&conn, c.id, false).unwrap();
        assert!(!get_clip(&conn, c.id).unwrap().favorite);

        update_name(&conn, c.id, "Ace.mp4", r"C:\c\Ace.mp4", Some("Ace")).unwrap();
        let r = get_clip(&conn, c.id).unwrap();
        assert_eq!((r.filename.as_str(), r.filepath.as_str(), r.title.as_deref()), ("Ace.mp4", r"C:\c\Ace.mp4", Some("Ace")));

        delete_row(&conn, c.id).unwrap();
        assert!(get_clip(&conn, c.id).is_err());
    }

    #[test]
    fn path_taken_is_case_insensitive_and_skips_self() {
        let conn = mem_db();
        let id = insert_clip(&conn, r"C:\c\Ace.mp4", &meta(1), "replay", None, None).unwrap().id;
        assert!(path_taken(&conn, Path::new(r"c:\C\ace.MP4"), None).unwrap());
        assert!(!path_taken(&conn, Path::new(r"C:\c\Ace.mp4"), Some(id)).unwrap());
        assert!(!path_taken(&conn, Path::new(r"C:\c\other.mp4"), None).unwrap());
    }

    #[test]
    fn storage_groups_by_parent() {
        let dir = temp_dir("storage");
        let a = dir.join("a");
        let b = dir.join("b");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let files = [(a.join("1.mp4"), 100usize), (a.join("2.mp4"), 50), (b.join("3.mp4"), 7)];
        let conn = mem_db();
        for (p, n) in &files {
            std::fs::write(p, vec![0u8; *n]).unwrap();
            insert_clip(&conn, &p.to_string_lossy(), &meta(*n as i64), "recording", None, None).unwrap();
        }
        // A missing clip adds nothing.
        insert_clip(&conn, &b.join("gone.mp4").to_string_lossy(), &meta(999), "recording", None, None).unwrap();

        let usage = storage_summary(&conn, |p: &Path| if p.ends_with("a") { Some(1234) } else { None }).unwrap();
        assert_eq!(usage.len(), 2);
        let ua = usage.iter().find(|u| Path::new(&u.folder) == a).unwrap();
        let ub = usage.iter().find(|u| Path::new(&u.folder) == b).unwrap();
        assert_eq!((ua.clips_bytes, ua.clip_count, ua.free_bytes), (150, 2, Some(1234)));
        assert_eq!((ub.clips_bytes, ub.clip_count, ub.free_bytes), (7, 1, None));
        // Biggest folder first.
        assert_eq!(Path::new(&usage[0].folder), a);
        std::fs::remove_dir_all(&dir).ok();
    }
}
