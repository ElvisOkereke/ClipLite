/// Application settings with JSON persistence.
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

/// All fields have #[serde(default)] so settings files written by older versions
/// (missing newer fields) still deserialize correctly instead of falling back
/// to Settings::default() entirely and wiping all persisted values.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Schema version; a file without it is v1 (field default 0 -> `migrate`).
    #[serde(default)]
    pub settings_version: u32,
    pub output_dir: String,
    pub default_format: String,
    pub default_fps: u32,
    pub default_quality_crf: u32,
    pub mic_device: Option<String>,
    pub mic_device_id: Option<String>,          // WASAPI endpoint ID for mic
    pub sys_audio_device: Option<String>,
    pub sys_audio_device_id: Option<String>,    // WASAPI endpoint ID for speaker loopback
    pub capture_cursor: bool,
    pub show_keystroke_hud: bool,
    pub hotkeys: HashMap<String, String>,
    pub hw_encoder: String,
    pub minimize_to_tray: bool,
    pub filename_template: String,
    pub replay_buffer_duration_secs: u32,   // 0 = disabled
    pub replay_output_dir: String,          // empty = same as output_dir
    pub replay_filename_template: String,   // e.g. "replay_{datetime}"
    pub selected_monitor: u32,              // last-used monitor index (0 = primary)
    pub max_replay_buffer_size_mb: u32,     // replay ring memory cap in MB (always bounded: 0 = DEFAULT_REPLAY_CAP_MB)
    /// After a replay save, drop the saved footage from the buffer so the next
    /// clip starts fresh (true), or keep the window rolling (false). Missing
    /// in older files -> the container `#[serde(default)]` gives true.
    pub replay_clear_after_save: bool,
    /// In-game pop-ups (overlay window) on clip/recording/buffer events.
    pub overlay_enabled: bool,
    /// Corner of the captured monitor the pop-ups appear in.
    pub overlay_corner: crate::overlay::Corner,
    /// REC timer chip while recording.
    pub overlay_rec_timer: bool,
    /// Short tone on save/start/stop. Off by default: system audio would
    /// record it into clips.
    pub overlay_sound: bool,
    /// Automatic diagnostics: `None` = never asked (the consent screen shows),
    /// `Some(true)` = on, `Some(false)` = Not now / off. Changed only through
    /// `set_diagnostics_consent` and `delete_my_data` (`save_settings` keeps it).
    pub diagnostics_consent: Option<bool>,
    /// Version of the privacy policy the `Some(true)` consent was given under
    /// (`None` = before versions existed, or never accepted). Rust-owned like
    /// `diagnostics_consent`. A yes under an older version than
    /// [`CURRENT_CONSENT_VERSION`] builds and sends nothing until re-accepted.
    pub diagnostics_consent_version: Option<u32>,
    /// Diagnostics server; empty disables uploading. Defaults to the build-time
    /// `CLIPLITE_DIAG_URL` and is stored only when changed from that, so a new
    /// build's endpoint applies to existing installs.
    #[serde(skip_serializing_if = "is_default_endpoint")]
    pub diagnostics_endpoint: String,
}

/// The diagnostics consent text/policy version. Bump it when the privacy
/// policy changes in a way that needs a fresh yes (2 = names the processors,
/// including the AI agent's).
pub const CURRENT_CONSENT_VERSION: u32 = 2;

impl Settings {
    /// Was the stored consent given under the current policy version?
    pub fn consent_version_ok(&self) -> bool {
        self.diagnostics_consent_version.is_some_and(|v| v >= CURRENT_CONSENT_VERSION)
    }

    /// Is automatic diagnostics on? A yes counts only under the current version.
    pub fn consent_effective(&self) -> bool {
        self.diagnostics_consent == Some(true) && self.consent_version_ok()
    }

    /// Record a consent answer; a yes stores the current policy version.
    pub fn set_consent(&mut self, consent: Option<bool>) {
        self.diagnostics_consent = consent;
        self.diagnostics_consent_version = (consent == Some(true)).then_some(CURRENT_CONSENT_VERSION);
    }

    /// Fields only Rust changes (diagnostics consent and endpoint): a settings
    /// form saved from an older copy must not overwrite them.
    pub fn keep_owned_from(&mut self, current: &Settings) {
        self.diagnostics_consent = current.diagnostics_consent;
        self.diagnostics_consent_version = current.diagnostics_consent_version;
        self.diagnostics_endpoint = current.diagnostics_endpoint.clone();
    }
}

/// The build's diagnostics endpoint (`CLIPLITE_DIAG_URL` at compile time; empty = none).
pub fn default_diag_endpoint() -> String {
    option_env!("CLIPLITE_DIAG_URL").unwrap_or("").trim().to_string()
}

fn is_default_endpoint(s: &str) -> bool {
    s == default_diag_endpoint()
}

/// Current settings schema. v2 = in-memory replay engine (WS2).
pub const SETTINGS_VERSION: u32 = 2;

/// Default replay ring memory cap; also replaces a cap of 0 (the ring is never unbounded).
pub const DEFAULT_REPLAY_CAP_MB: u32 = 512;

impl Default for Settings {
    fn default() -> Self {
        let mut hotkeys = HashMap::new();
        // Ctrl+Alt+F-keys: rarely used by games, browsers, Discord or editors,
        // and RegisterHotKey-able. Existing saved bindings are never rewritten.
        hotkeys.insert("replay_save".to_string(),   "Ctrl+Alt+F12".to_string());
        hotkeys.insert("replay_toggle".to_string(), "Ctrl+Alt+F8".to_string());
        hotkeys.insert("start".to_string(),         "Ctrl+Alt+F9".to_string());
        hotkeys.insert("stop".to_string(),          "Ctrl+Alt+F10".to_string());
        hotkeys.insert("pause".to_string(),         "Ctrl+Alt+F11".to_string());
        hotkeys.insert("library".to_string(),       "Ctrl+Alt+F7".to_string());

        let output_dir = dirs::video_dir()
            .unwrap_or_else(|| dirs::home_dir().unwrap_or_default())
            .join("ClipLite")
            .to_string_lossy()
            .to_string();

        Self {
            settings_version: SETTINGS_VERSION,
            output_dir,
            default_format: "mp4".to_string(),
            default_fps: 30,
            default_quality_crf: 28,
            mic_device: None,
            mic_device_id: None,
            sys_audio_device: None,
            sys_audio_device_id: None,
            capture_cursor: true,
            show_keystroke_hud: true,
            hotkeys,
            hw_encoder: "auto".to_string(),
            minimize_to_tray: true,
            filename_template: "recording_{datetime}".to_string(),
            replay_buffer_duration_secs: 60,
            replay_output_dir: String::new(),   // empty = same as output_dir
            replay_filename_template: "replay_{datetime}".to_string(),
            selected_monitor: 0,
            max_replay_buffer_size_mb: DEFAULT_REPLAY_CAP_MB,
            replay_clear_after_save: true,
            overlay_enabled: true,
            overlay_corner: crate::overlay::Corner::TopRight,
            overlay_rec_timer: true,
            overlay_sound: false,
            diagnostics_consent: None,
            diagnostics_consent_version: None,
            diagnostics_endpoint: default_diag_endpoint(),
        }
    }
}

pub use cliplite_core::paths::app_dir;

impl Settings {
    /// Upgrade an older settings file in place; true if anything changed.
    /// v1 -> v2: buffer on by default (0 -> 60 s), recordings are MP4 only,
    /// the old 500 MB default cap and 0 ("unlimited") become 512 MB.
    pub fn migrate(&mut self) -> bool {
        if self.settings_version >= SETTINGS_VERSION {
            return false;
        }
        if self.replay_buffer_duration_secs == 0 {
            self.replay_buffer_duration_secs = 60;
        }
        if matches!(self.default_format.as_str(), "webm" | "gif") {
            self.default_format = "mp4".to_string();
        }
        if matches!(self.max_replay_buffer_size_mb, 0 | 500) {
            self.max_replay_buffer_size_mb = DEFAULT_REPLAY_CAP_MB;
        }
        self.settings_version = SETTINGS_VERSION;
        true
    }

    fn settings_path() -> PathBuf {
        app_dir().join("settings.json")
    }

    pub fn load() -> Self {
        let path = Self::settings_path();
        if !path.exists() {
            return Self::default();
        }
        let content = match std::fs::read_to_string(&path) {
            Ok(c) => c,
            Err(e) => { log::warn!("Failed to read settings: {e}"); return Self::default(); }
        };
        match serde_json::from_str::<Self>(&content) {
            Ok(mut s) => {
                let from = s.settings_version;
                if s.migrate() {
                    log::info!("Settings migrated from v{from} to v{SETTINGS_VERSION}");
                    if let Err(e) = s.save() {
                        log::warn!("Failed to save migrated settings: {e}");
                    }
                }
                s
            }
            Err(e) => {
                log::warn!("Failed to parse settings ({e}), using defaults. \
                            Old file backed up as settings.json.bak");
                // Back up the corrupt file before overwriting
                let bak = path.with_extension("json.bak");
                std::fs::copy(&path, &bak).ok();
                Self::default()
            }
        }
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let path = Self::settings_path();
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::write(&path, serde_json::to_string_pretty(self)?)?;
        Ok(())
    }

    pub fn resolve_output_dir(&self) -> PathBuf {
        let expanded = expand_home(&self.output_dir);
        std::fs::create_dir_all(&expanded).ok();
        expanded
    }

    /// Folders the webview may load files from through the asset protocol
    /// (`convertFileSrc`): thumbnails, recordings, replay clips. Empty
    /// settings are skipped (an empty path would mean the working directory),
    /// and so are drive roots and the bare home folder: an output folder set
    /// to `C:\` must not expose the whole drive.
    pub fn asset_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = vec![app_dir().join("thumbnails")];
        let replay = if self.replay_output_dir.is_empty() { &self.output_dir } else { &self.replay_output_dir };
        for d in [&self.output_dir, replay] {
            if d.trim().is_empty() {
                continue;
            }
            let p = expand_home(d);
            let too_broad = p.parent().is_none() || dirs::home_dir().is_some_and(|h| same_dir(&p, &h));
            if !too_broad && !dirs.contains(&p) {
                dirs.push(p);
            }
        }
        dirs
    }

    pub fn build_output_path(&self, extension: &str, app: Option<&str>) -> PathBuf {
        let now  = chrono::Local::now();
        let name = self.apply_template(&self.filename_template, &now, app);
        free_path(&self.resolve_output_dir(), &name, extension)
    }

    pub fn build_replay_output_path(&self, extension: &str, app: Option<&str>) -> PathBuf {
        let now = chrono::Local::now();
        let name = self.apply_template(&self.replay_filename_template, &now, app);
        let dir = if self.replay_output_dir.is_empty() {
            self.resolve_output_dir()
        } else {
            let d = PathBuf::from(&self.replay_output_dir);
            std::fs::create_dir_all(&d).ok();
            d
        };
        free_path(&dir, &name, extension)
    }

    fn apply_template(&self, template: &str, now: &chrono::DateTime<chrono::Local>, app: Option<&str>) -> String {
        let app = crate::clip_files::sanitize_title(app.unwrap_or("Desktop"));
        template
            .replace("{datetime}", &now.format("%Y%m%d_%H%M%S").to_string())
            .replace("{date}",     &now.format("%Y%m%d").to_string())
            .replace("{time}",     &now.format("%H%M%S").to_string())
            // Last: an app name containing "{date}" must stay literal.
            .replace("{app}",      &app)
    }
}

/// Equal ignoring trailing separators and ASCII case (Windows paths).
/// `dir/name.ext` that does not exist yet (FFmpeg runs with `-y`, so an
/// existing file would be overwritten); `extension` carries its leading dot.
fn free_path(dir: &std::path::Path, name: &str, extension: &str) -> PathBuf {
    crate::clip_files::unique_path(dir, name, extension.trim_start_matches('.'), |p| p.exists())
}

fn same_dir(a: &std::path::Path, b: &std::path::Path) -> bool {
    let norm = |p: &std::path::Path| p.to_string_lossy().trim_end_matches(['/', '\\']).replace('/', "\\").to_ascii_lowercase();
    norm(a) == norm(b)
}

/// `~`, `~/x` or `~\x` -> the home directory; anything else unchanged.
fn expand_home(dir: &str) -> PathBuf {
    match (dir.strip_prefix('~'), dirs::home_dir()) {
        (Some(rest), Some(home)) => home.join(rest.trim_start_matches(['/', '\\'])),
        _ => PathBuf::from(dir),
    }
}

#[derive(Default)]
pub struct SettingsState(pub Mutex<Settings>);

#[cfg(test)]
mod tests {
    use super::*;

    fn v1(duration: u32, format: &str, cap: u32) -> Settings {
        let json = serde_json::json!({
            "replay_buffer_duration_secs": duration,
            "default_format": format,
            "max_replay_buffer_size_mb": cap,
        });
        serde_json::from_value(json).unwrap()
    }

    #[test]
    fn file_without_version_is_v1() {
        assert_eq!(v1(0, "gif", 500).settings_version, 0);
        assert_eq!(Settings::default().settings_version, SETTINGS_VERSION);
    }

    #[test]
    fn migrate_v1_defaults() {
        let mut s = v1(0, "gif", 500);
        assert!(s.migrate());
        assert_eq!((s.replay_buffer_duration_secs, s.default_format.as_str(), s.max_replay_buffer_size_mb, s.settings_version),
                   (60, "mp4", 512, 2));
        let mut w = v1(30, "webm", 100);
        assert!(w.migrate());
        assert_eq!((w.replay_buffer_duration_secs, w.default_format.as_str(), w.max_replay_buffer_size_mb), (30, "mp4", 100));
    }

    #[test]
    fn migrate_maps_zero_cap_to_default() {
        let mut s = v1(120, "mp4", 0);
        assert!(s.migrate());
        assert_eq!((s.max_replay_buffer_size_mb, s.replay_buffer_duration_secs, s.settings_version), (512, 120, 2));
    }

    #[test]
    fn migrate_keeps_user_choices() {
        let mut s = v1(180, "mp4", 2048);
        let before = serde_json::to_value(&s).unwrap();
        assert!(s.migrate());
        let mut after = serde_json::to_value(&s).unwrap();
        assert_eq!(after["settings_version"], 2);
        after["settings_version"] = before["settings_version"].clone();
        assert_eq!(after, before, "only the version changes");
    }

    #[test]
    fn migrate_is_idempotent() {
        let mut s = v1(0, "gif", 500);
        assert!(s.migrate());
        let once = serde_json::to_value(&s).unwrap();
        assert!(!s.migrate());
        assert_eq!(serde_json::to_value(&s).unwrap(), once);
        assert!(!Settings::default().clone().migrate(), "fresh defaults are already v2");
    }

    #[test]
    fn settings_defaults_overlay() {
        let d = Settings::default();
        assert_eq!((d.overlay_enabled, d.overlay_corner, d.overlay_rec_timer, d.overlay_sound),
                   (true, crate::overlay::Corner::TopRight, true, false));
        // A file written before the overlay existed loads the same defaults.
        let mut s: Settings = serde_json::from_value(serde_json::json!({ "settings_version": 2 })).unwrap();
        assert_eq!((s.overlay_enabled, s.overlay_corner, s.overlay_rec_timer, s.overlay_sound),
                   (true, crate::overlay::Corner::TopRight, true, false));
        assert!(!s.migrate(), "no schema bump");
        let v = serde_json::to_value(&d).unwrap();
        assert_eq!(v["overlay_corner"], "top-right");
    }

    #[test]
    fn clear_after_save_defaults_on_for_new_and_existing_files() {
        assert!(Settings::default().replay_clear_after_save);
        // A v2 file written before the setting existed gets the default too,
        // without a schema bump.
        let mut s: Settings = serde_json::from_value(serde_json::json!({ "settings_version": 2 })).unwrap();
        assert!(s.replay_clear_after_save);
        assert!(!s.migrate());
        let off: Settings =
            serde_json::from_value(serde_json::json!({ "settings_version": 2, "replay_clear_after_save": false })).unwrap();
        assert!(!off.replay_clear_after_save, "a saved choice is kept");
    }

    #[test]
    fn diagnostics_settings_default_and_round_trip() {
        let d = Settings::default();
        assert_eq!(d.diagnostics_consent, None, "never asked");
        assert_eq!(d.diagnostics_endpoint, default_diag_endpoint());
        // Existing files (no field) load as never asked, without a schema bump.
        let mut s: Settings = serde_json::from_value(serde_json::json!({ "settings_version": 2 })).unwrap();
        assert_eq!(s.diagnostics_consent, None);
        assert!(!s.migrate());
        let v = serde_json::to_value(&d).unwrap();
        assert_eq!(v["diagnostics_consent"], serde_json::Value::Null);
        assert!(v.get("diagnostics_endpoint").is_none(), "the build default is not pinned in the file");
        let on = Settings { diagnostics_consent: Some(false), diagnostics_endpoint: "https://custom.example/x".into(), ..d };
        let back: Settings = serde_json::from_value(serde_json::to_value(&on).unwrap()).unwrap();
        assert_eq!(back.diagnostics_consent, Some(false));
        assert_eq!(back.diagnostics_endpoint, "https://custom.example/x");
    }

    #[test]
    fn form_save_keeps_rust_owned_diagnostics_fields() {
        let current = Settings {
            diagnostics_consent: Some(false),
            diagnostics_endpoint: "https://custom.example".into(),
            ..Settings::default()
        };
        // A form copy taken while consent was still on.
        let mut incoming = Settings { diagnostics_consent: Some(true), default_fps: 60, ..Settings::default() };
        incoming.keep_owned_from(&current);
        assert_eq!(incoming.diagnostics_consent, Some(false));
        assert_eq!(incoming.diagnostics_endpoint, "https://custom.example");
        assert_eq!(incoming.default_fps, 60, "form fields are kept");
    }

    #[test]
    fn old_consent_without_version_requires_reconsent() {
        let old: Settings =
            serde_json::from_value(serde_json::json!({ "settings_version": 2, "diagnostics_consent": true })).unwrap();
        assert_eq!(old.diagnostics_consent_version, None);
        assert!(!old.consent_version_ok(), "a yes given under the old policy is not enough");
        assert!(!old.consent_effective(), "nothing is built or sent on it");
        let stale = Settings { diagnostics_consent: Some(true), diagnostics_consent_version: Some(1), ..Settings::default() };
        assert!(!stale.consent_version_ok());
        let current = Settings {
            diagnostics_consent: Some(true),
            diagnostics_consent_version: Some(CURRENT_CONSENT_VERSION),
            ..Settings::default()
        };
        assert!(current.consent_version_ok() && current.consent_effective());
    }

    #[test]
    fn accepting_stores_current_version() {
        let mut s = Settings::default();
        s.set_consent(Some(true));
        assert_eq!(s.diagnostics_consent, Some(true));
        assert_eq!(s.diagnostics_consent_version, Some(CURRENT_CONSENT_VERSION));
        assert_eq!(CURRENT_CONSENT_VERSION, 2);
        assert!(s.consent_effective());
        s.set_consent(Some(false));
        assert_eq!(s.diagnostics_consent_version, None, "a no records no version");
        assert!(!s.consent_effective());
    }

    #[test]
    fn form_save_keeps_consent_version() {
        let current = Settings { diagnostics_consent_version: Some(2), ..Settings::default() };
        let mut incoming = Settings::default();
        incoming.keep_owned_from(&current);
        assert_eq!(incoming.diagnostics_consent_version, Some(2));
    }

    /// `asset_dirs()[0]` is `app_dir()/thumbnails`; other tests may set
    /// CLIPLITE_HOME concurrently, so only its last component is checked.
    fn outputs(s: &Settings) -> Vec<PathBuf> {
        let d = s.asset_dirs();
        assert!(d[0].ends_with("thumbnails"), "{d:?}");
        d[1..].to_vec()
    }

    #[test]
    fn asset_dirs_cover_thumbnails_and_both_output_folders() {
        let s = Settings { output_dir: r"D:\Vids".into(), replay_output_dir: r"E:\Replays".into(), ..Settings::default() };
        assert_eq!(outputs(&s), vec![PathBuf::from(r"D:\Vids"), PathBuf::from(r"E:\Replays")]);
    }

    #[test]
    fn asset_dirs_refuse_drive_roots_and_the_home_dir() {
        for dir in [r"C:\", "Y:/", "C:", r"\\server\share\","~", "~/"] {
            let s = Settings { output_dir: dir.into(), replay_output_dir: String::new(), ..Settings::default() };
            assert!(outputs(&s).is_empty(), "{dir} must not be exposed: {:?}", outputs(&s));
        }
        let home = dirs::home_dir().unwrap();
        let s = Settings {
            output_dir: home.to_string_lossy().into_owned(),
            replay_output_dir: r"D:\Replays".into(),
            ..Settings::default()
        };
        assert_eq!(outputs(&s), vec![PathBuf::from(r"D:\Replays")], "a safe folder next to a refused one stays");
    }

    #[test]
    fn asset_dirs_expand_home_and_skip_duplicates_and_empties() {
        let home = dirs::home_dir().unwrap();
        let same = Settings { output_dir: "~/Clips".into(), replay_output_dir: String::new(), ..Settings::default() };
        assert_eq!(outputs(&same), vec![home.join("Clips")]);
        let back = Settings { output_dir: r"~\Clips".into(), replay_output_dir: String::new(), ..Settings::default() };
        assert_eq!(outputs(&back), vec![home.join("Clips")]);
        let twice = Settings { output_dir: r"D:\V".into(), replay_output_dir: r"D:\V".into(), ..Settings::default() };
        assert_eq!(outputs(&twice), vec![PathBuf::from(r"D:\V")]);
        let none = Settings { output_dir: String::new(), replay_output_dir: String::new(), ..Settings::default() };
        assert!(outputs(&none).is_empty(), "never allow the working directory");
    }

    #[test]
    fn default_hotkeys_avoid_common_app_shortcuts() {
        let d = Settings::default().hotkeys;
        let want = [
            ("replay_save", "Ctrl+Alt+F12"),
            ("replay_toggle", "Ctrl+Alt+F8"),
            ("start", "Ctrl+Alt+F9"),
            ("stop", "Ctrl+Alt+F10"),
            ("pause", "Ctrl+Alt+F11"),
            ("library", "Ctrl+Alt+F7"),
        ];
        assert_eq!(d.len(), want.len());
        for (action, chord) in want {
            assert_eq!(d.get(action).map(String::as_str), Some(chord), "{action}");
        }
    }

    #[test]
    fn saved_bindings_are_not_migrated() {
        let json = serde_json::json!({
            "settings_version": 1,
            "hotkeys": {
                "replay_save": "CommandOrControl+Backquote",
                "start": "",
                "annotate": "CommandOrControl+Shift+A",
            },
        });
        let mut s: Settings = serde_json::from_value(json).unwrap();
        s.migrate();
        assert_eq!(s.hotkeys.len(), 3);
        assert_eq!(s.hotkeys["replay_save"], "CommandOrControl+Backquote");
        assert_eq!(s.hotkeys["start"], "");
        assert_eq!(s.hotkeys["annotate"], "CommandOrControl+Shift+A");
    }

    #[test]
    fn output_path_never_overwrites_an_existing_file() {
        let dir = std::env::temp_dir().join(format!("cliplite_unique_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Valorant.mp4"), b"x").unwrap();
        let s = Settings {
            filename_template: "{app}".into(),
            replay_filename_template: "{app}".into(),
            output_dir: dir.to_string_lossy().into_owned(),
            replay_output_dir: dir.to_string_lossy().into_owned(),
            ..Settings::default()
        };
        let name = |p: PathBuf| p.file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(name(s.build_output_path(".mp4", Some("Valorant"))), "Valorant (2).mp4");
        assert_eq!(name(s.build_replay_output_path(".mp4", Some("Valorant"))), "Valorant (2).mp4");
        assert_eq!(name(s.build_output_path(".mp4", Some("Other"))), "Other.mp4");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn template_app_token() {
        let s = Settings { filename_template: "{app}_{datetime}".into(), ..Settings::default() };
        let name = |app| s.build_output_path(".mp4", app).file_name().unwrap().to_string_lossy().into_owned();
        assert!(name(Some("Valorant")).starts_with("Valorant_"));
        assert!(name(None).starts_with("Desktop_"));
        assert!(name(Some("A/B: C")).starts_with("AB C_"));
        assert!(name(Some("{time}")).starts_with("{time}_"));
    }
}
