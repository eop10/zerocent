mod bridge;
mod commands;
// Нативное меню — desktop-платформы (Tauri не собирает menu под Android).
#[cfg(desktop)]
mod menu;

use tauri::Manager;

#[cfg(target_os = "android")]
pub struct MicHandle(pub tauri::plugin::PluginHandle<tauri::Wry>);
#[cfg(not(target_os = "android"))]
pub struct MicHandle;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let mic_plugin = tauri::plugin::Builder::<tauri::Wry>::new("mic")
        .setup(|app, api| {
            #[cfg(target_os = "android")]
            {
                let handle = api.register_android_plugin("app.unisono.tuner", "MicPlugin")?;
                app.manage(MicHandle(handle));
            }
            #[cfg(not(target_os = "android"))]
            {
                let _ = api;
                app.manage(MicHandle);
            }
            Ok(())
        })
        .build();

    tauri::Builder::default()
        .plugin(mic_plugin)
        .plugin(tauri_plugin_opener::init())
        .manage(bridge::AppState::new())
        .invoke_handler(tauri::generate_handler![
            commands::get_catalog,
            commands::start_listening,
            commands::stop_listening,
            commands::set_reference,
            commands::select_instrument,
            commands::select_tuning,
            commands::select_string,
            commands::set_tolerance,
            commands::set_gate_db,
            commands::set_sensitivity,
            commands::set_low_range,
            commands::set_capo,
            commands::set_temperament,
            commands::apply_config,
            commands::get_string_targets,
            commands::get_note_hz,
            commands::get_settings,
            commands::save_settings,
            commands::get_presets,
            commands::save_preset,
            commands::delete_preset,
            commands::export_presets_file,
            commands::get_input_devices,
            commands::set_input_device,
            commands::get_diagnostics,
            commands::platform,
            commands::has_mic_permission,
            commands::request_mic,
            commands::open_app_settings,
            commands::keep_screen_on,
            commands::vibrate,
        ])
        .on_window_event(|window, event| {
            if matches!(event, tauri::WindowEvent::Destroyed) {
                // Окно закрыто — захват останавливаем в worker-потоке, не блокируя GUI (P1-7).
                let handle = window.app_handle().clone();
                tauri::async_runtime::spawn_blocking(move || {
                    handle.state::<bridge::AppState>().stop();
                });
            }
        })
        .setup(|app| {
            // Каталог конфигурации: настройки и пресеты переживают перезапуск (5.2).
            let mut initial_lang = String::from("ru");
            match app.path().app_config_dir() {
                Ok(dir) => {
                    let state = app.state::<bridge::AppState>();
                    match tuner_storage::Store::open(&dir) {
                        Ok(store) => {
                            initial_lang = state.set_store(store);
                        }
                        Err(e) => log::warn!("хранилище недоступно: {e}"),
                    }
                }
                Err(e) => log::warn!("каталог конфигурации недоступен: {e}"),
            }
            // Нативное меню (6.7): после загрузки языка из настроек, ошибки не критичны.
            #[cfg(desktop)]
            {
                if let Err(e) = menu::build(app.handle(), &initial_lang) {
                    log::warn!("меню не собрано: {e}");
                }
                menu::attach_handler(app.handle());
            }
            #[cfg(not(desktop))]
            let _ = initial_lang;
            let mut log_builder = tauri_plugin_log::Builder::default()
                .clear_targets()
                .level(if cfg!(debug_assertions) {
                    log::LevelFilter::Info
                } else {
                    log::LevelFilter::Warn
                })
                .max_file_size(512_000)
                .rotation_strategy(tauri_plugin_log::RotationStrategy::KeepSome(3))
                .target(tauri_plugin_log::Target::new(
                    tauri_plugin_log::TargetKind::LogDir {
                        file_name: Some("zerocent".into()),
                    },
                ));
            if cfg!(debug_assertions) {
                log_builder = log_builder.target(tauri_plugin_log::Target::new(
                    tauri_plugin_log::TargetKind::Stdout,
                ));
            }
            app.handle().plugin(log_builder.build())?;
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while building tauri application");
}
