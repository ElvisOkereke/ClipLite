mod capture_config;
mod commands;
use cliplite_core::{audio, ffmpeg};
mod recorder;
mod library;
mod clip_files;
mod settings;
mod tray;
mod hotkey_listener;
mod hotkey_actions;
mod elevation;
mod source_app;
mod test_mode;
mod overlay;
mod sound;
mod diagnostics;

use std::sync::Mutex;
use tauri::Manager;

/// Cached hardware encoder name, detected once at startup.
#[derive(Default)]
pub struct EncoderCache(pub Mutex<String>);

/// Handle to the global hotkey listener thread — wrapped in Option so it can be replaced.
pub struct HotkeyListenerHandle(pub Mutex<Option<hotkey_listener::HotkeyListener>>);

impl Default for HotkeyListenerHandle {
    fn default() -> Self {
        Self(Mutex::new(None))
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // JSON logs in app_dir()/logs/app.<date>.jsonl (see cliplite_core::telemetry)
    let _log_guard = cliplite_core::telemetry::init_json_logging("app");
    // Crash records (panic hook) and the unclean-shutdown marker.
    diagnostics::begin_session();

    tauri::Builder::default()
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_fs::init())
        .plugin(tauri_plugin_notification::init())
        .manage(recorder::RecorderState::default())
        .manage(settings::SettingsState::default())
        .manage(EncoderCache::default())
        .manage(HotkeyListenerHandle::default())
        .manage(source_app::LastApp::default())
        .manage(overlay::OverlayState::default())
        .manage(diagnostics::DiagState::default())
        .invoke_handler(tauri::generate_handler![
            commands::find_ffmpeg,
            commands::detect_hw_encoder,
            commands::start_recording,
            commands::stop_recording,
            commands::pause_recording,
            commands::resume_recording,
            commands::get_recording_status,
            commands::start_replay,
            commands::stop_replay,
            commands::save_replay,
            commands::list_audio_devices,
            commands::list_system_audio_devices,
            commands::get_clips,
            commands::remove_clip,
            commands::rename_clip,
            commands::set_favorite,
            commands::reveal_in_explorer,
            commands::copy_files_to_clipboard,
            commands::storage_summary,
            commands::update_clip_tags,
            commands::add_clip,
            commands::get_settings,
            commands::save_settings,
            commands::apply_hotkeys,
            commands::get_monitors,
            commands::open_path,
            commands::export_clip,
            commands::apply_capture_settings,
            commands::generate_thumbnail,
            commands::get_debug_state,
            commands::simulate_hotkey,
            commands::begin_hotkey_capture,
            commands::cancel_hotkey_capture,
            commands::describe_hotkeys,
            commands::default_hotkeys,
            commands::chord_from_web,
            commands::diagnostics_status,
            commands::set_diagnostics_consent,
            commands::send_report_now,
            commands::confirm_send,
            commands::open_reports_folder,
            commands::delete_my_data,
            overlay::overlay_ready,
            overlay::hide_overlay,
        ])
        .setup(|app| {
            library::init_db().expect("Failed to initialize database");

            let settings = settings::Settings::load();
            *app.state::<settings::SettingsState>().0.lock().unwrap() = settings.clone();
            allow_asset_dirs(app.handle(), &settings);
            // Diagnostics upload queue (background thread; consent checked per pass).
            diagnostics::start_uploader(app.handle().clone());

            tray::setup_tray(app)?;

            // In-game pop-ups: hidden until a notice; a failure only loses pop-ups.
            if let Err(e) = overlay::create(app.handle()) {
                log::warn!("overlay window not created: {e}");
            }

            // Hotkeys: input thread (hooks + RegisterHotKey) feeding a
            // dispatcher that runs the actions in Rust (hotkey_listener.rs).
            let listener = hotkey_listener::HotkeyListener::start(
                app.handle().clone(),
                settings.hotkeys.clone(),
            );
            *app.state::<HotkeyListenerHandle>().0.lock().unwrap() = Some(listener);

            elevation::spawn_poller(app.handle().clone());

            // Detect the hardware encoder once at startup, then turn the
            // replay buffer on if Settings has it on (test mode uses the same path).
            let app_handle = app.handle().clone();
            let hw_pref   = settings.hw_encoder.clone();
            std::thread::spawn(move || {
                let encoder = if hw_pref == "auto" {
                    ffmpeg::detect_hw_encoder()
                } else {
                    hw_pref
                };
                log::info!("Encoder detected: {encoder}");
                *app_handle.state::<EncoderCache>().inner().0.lock().unwrap() = encoder;
                diagnostics::check_previous_crashes(&app_handle);
                commands::start_buffer_at_launch(&app_handle);
            });

            if let Some(win) = app.get_webview_window("main") {
                win.show().ok();
                #[cfg(debug_assertions)]
                win.open_devtools();
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while running tauri application")
        .run(|app, event| {
            if let tauri::RunEvent::Exit = event {
                diagnostics::end_session();
                return;
            }
            if let tauri::RunEvent::WindowEvent {
                label,
                event: tauri::WindowEvent::CloseRequested { api, .. },
                ..
            } = event {
                if label == "main" {
                    api.prevent_close();
                    if let Some(win) = app.get_webview_window("main") {
                        win.hide().ok();
                    }
                }
            }
        });
}

/// Let the webview load thumbnails and clips (`convertFileSrc`) from the
/// folders `settings` names, on top of the static scope in tauri.conf.json
/// (which cannot know a configured output folder or `CLIPLITE_HOME`).
/// Folders allowed earlier stay allowed until the app restarts.
pub fn allow_asset_dirs(app: &tauri::AppHandle, settings: &settings::Settings) {
    let scope = app.asset_protocol_scope();
    for dir in settings.asset_dirs() {
        if let Err(e) = scope.allow_directory(&dir, true) {
            log::warn!("asset protocol: cannot allow {}: {e}", dir.display());
        }
    }
}

/// Replace the hotkey listener with one for `hotkeys`. The old listener is
/// fully stopped first (hooks removed, `RegisterHotKey` ids unregistered,
/// threads joined), so hooks are never doubled and no stale registration is
/// left behind.
pub fn reregister_hotkeys(
    app:     &tauri::AppHandle,
    hotkeys: &std::collections::HashMap<String, String>,
) {
    let handle = app.state::<HotkeyListenerHandle>();
    // Take it out under the lock; stop it with the lock released.
    let old = handle.0.lock().unwrap().take();
    if let Some(listener) = old {
        listener.stop_and_wait();
    }
    let listener = hotkey_listener::HotkeyListener::start(app.clone(), hotkeys.clone());
    *handle.0.lock().unwrap() = Some(listener);
}
