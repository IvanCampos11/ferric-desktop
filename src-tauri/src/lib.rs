//! Ferric desktop client. See README.md for the architecture overview.

mod api;
mod artwork;
mod auth;
mod auto_update;
mod autostart;
mod cloudsaves;
mod collections;
mod commands;
mod compat;
mod disk;
mod downloads;
mod emulators;
mod error;
mod fsutil;
mod gamepad;
mod hostenv;
mod import;
mod installs;
mod lan;
mod launch_options;
mod launcher;
mod library;
mod library_order;
mod moves;
mod notify;
mod pairing;
mod paths;
mod playtime;
mod problems;
mod saves;
mod sessions;
mod settings;
mod state;
mod tray;
mod tv;
mod updates;
mod updates_policy;
mod uploads;
mod usage;

use tauri::Manager;

pub fn run() {
    raise_open_file_limit();
    tauri::Builder::default()
        // Must be first: a second launch just focuses the existing window.
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            tray::show_window(app);
            tv::on_second_launch(app, &args);
        }))
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            Some(vec![tray::AUTOSTART_ARG]),
        ))
        .plugin(
            tauri_plugin_log::Builder::new()
                .level(log::LevelFilter::Info)
                .build(),
        )
        // Used from Rust only; the webview has no permission to call them.
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(updates::Pending::default())
        .manage(lan::Lan::default())
        .manage(tray::Tray::default())
        .manage(tv::TvLaunch::from_env())
        .register_asynchronous_uri_scheme_protocol(artwork::SCHEME, artwork::protocol)
        .setup(|app| {
            let state = state::AppState::load(app.handle())?;
            app.manage(state);
            collections::start(app.handle().clone());
            downloads::start_worker(app.handle().clone());
            updates::start_checker(app.handle().clone());
            auto_update::start(app.handle().clone());
            problems::start(app.handle().clone());
            sessions::reattach(app.handle().clone());
            lan::apply(app.handle());
            lan::start_backfill(app.handle().clone());
            tray::setup(app.handle());
            autostart::sync(app.handle());
            // The window starts hidden (see tauri.conf.json) so a start in
            // the tray doesn't flash it.
            if !tray::start_hidden(app.handle()) {
                tray::show_window(app.handle());
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if window.label() == "main" && tray::hides_on_close(window.app_handle()) {
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::app_info,
            commands::session_get,
            commands::pair_start,
            commands::pair_cancel,
            commands::pair_open_browser,
            commands::sign_out,
            commands::library_get,
            commands::game_get,
            collections::commands::collections_get,
            collections::commands::collections_sync,
            collections::commands::collections_create,
            collections::commands::collections_rename,
            collections::commands::collections_delete,
            collections::commands::collections_set_game,
            commands::install_game,
            commands::verify_game,
            commands::queue::cancel_download,
            commands::queue::downloads_get,
            commands::queue::downloads_pause_all,
            commands::queue::downloads_resume_all,
            commands::quit_app,
            commands::uninstall_game,
            auto_update::commands::auto_update_get,
            auto_update::commands::auto_update_set,
            commands::playing::launch_game,
            commands::playing::saves_resolve,
            commands::playing::saves_status,
            commands::playing::saves_restore,
            commands::playing::saves_backups,
            commands::playing::saves_restore_backup,
            commands::playing::open_save_backups,
            commands::playing::stop_game,
            commands::playing::open_install_dir,
            commands::playing::open_save_location,
            launch_options::commands::launch_options_get,
            launch_options::commands::launch_options_set,
            commands::compat_tools,
            commands::set_game_compat_tool,
            commands::open_prefix_dir,
            commands::upload::upload_targets,
            commands::upload::upload_pick_dir,
            commands::upload::upload_scan,
            commands::upload::upload_pick_file,
            commands::upload::upload_start,
            commands::upload::uploads_list,
            commands::upload::upload_resume,
            commands::upload::upload_pause,
            commands::upload::upload_cancel,
            commands::settings::settings_get,
            commands::settings::settings_update,
            commands::settings::lan_status,
            commands::pick_library_dir,
            disk::disk_free,
            usage::disk_usage,
            moves::install_move,
            problems::commands::problems_list,
            problems::commands::problem_send,
            problems::diagnostics::diagnostics_export,
            emulators::emulators_get,
            emulators::emulator_pick,
            import::import_candidates,
            import::import_pick_dir,
            import::import_preview,
            import::import_start,
            updates::update_check,
            updates::update_install,
            updates::update_open_page,
            tv::tv_start,
            tv::tv_fullscreen,
            tv::tv_focus,
            tv::tv_pads,
            tv::tv_log,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Ferric");
}

/// Raises the soft open-file limit to the hard limit. Desktops and AppImages
/// often start apps at 1024, which parallel downloads of many small files and
/// games launched from here (Proton especially) can run into.
fn raise_open_file_limit() {
    #[cfg(target_os = "linux")]
    {
        let mut lim = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: plain syscalls on a local struct.
        unsafe {
            if libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) == 0 && lim.rlim_cur < lim.rlim_max {
                let wanted = libc::rlimit {
                    rlim_cur: lim.rlim_max,
                    rlim_max: lim.rlim_max,
                };
                libc::setrlimit(libc::RLIMIT_NOFILE, &wanted);
            }
        }
    }
}
