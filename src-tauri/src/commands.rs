//! Команды Tauri (3.5): каталог и управление захватом/движком.
//! Тонкие обёртки над [`AppState`]; центы и ноты считает движок, не bridge.

use tauri::ipc::Channel;
use tauri::{AppHandle, Manager, State};
use tuner_audio::AudioError;
use tuner_core::engine::{Sensitivity, StringTarget, Temperament, TunerState};
use tuner_core::music::InstrumentRegistry;

use crate::bridge::{AppState, ConfigDto, DiagnosticsSummary, EffectiveConfig, TuningSpec};

/// Каталог для UI: инструменты и встроенные строи из ядра, без дублей в TS.
/// Пользовательские строи приезжают из tuner-storage (4B), не отсюда.
#[tauri::command]
pub fn get_catalog() -> serde_json::Value {
    log::info!("get_catalog");
    let reg = InstrumentRegistry::new();
    let tunings: Vec<_> = reg
        .instruments()
        .iter()
        .flat_map(|i| reg.tunings_for(i.id))
        .collect();
    serde_json::json!({
        "instruments": tuner_core::music::INSTRUMENTS,
        "tunings": tunings,
    })
}

/// Начать прослушивание: состояния уходят в `channel` (30–60 Гц, 3.6),
/// сырое аудио через IPC не передаётся. Ошибка устройства — `AudioError`
/// в UI-стор превращается в `error`/`nopermission`.
/// Не блокирует главный поток (3.3): TCC-запрос ожидает в `spawn_blocking`.
#[tauri::command]
pub async fn start_listening(
    app: AppHandle,
    channel: Channel<TunerState>,
) -> Result<(), AudioError> {
    log::info!("start_listening");
    let sink = crate::bridge::channel_sink(channel);
    let result =
        tauri::async_runtime::spawn_blocking(move || app.state::<AppState>().start_capture(sink))
            .await
            .map_err(|e| AudioError::Stream(format!("поток запуска упал: {e}")))?;
    if let Err(e) = &result {
        log::warn!("start_listening не удался: {e}");
    }
    result
}

/// Остановить прослушивание: cpal и поток анализа (включая закрытие окна).
/// Выполняется в `spawn_blocking`, чтобы не блокировать главный поток.
#[tauri::command]
pub async fn stop_listening(app: AppHandle) {
    if let Err(e) = tauri::async_runtime::spawn_blocking(move || {
        app.state::<AppState>().stop();
    })
    .await
    {
        log::warn!("stop_listening не удался: {e}");
    }
}

/// Опорная частота A4, Гц (400–480): движок пересчитывает цели без скачка.
#[tauri::command]
pub fn set_reference(hz: f64, state: State<'_, AppState>) {
    state.set_reference(hz);
}

/// Инструмент: первый строй из реестра; хроматика убирает струны (D-6).
#[tauri::command]
pub fn select_instrument(id: String, state: State<'_, AppState>) {
    state.select_instrument(&id);
}

/// Строй целиком: и встроенный, и пользовательский (UI всегда имеет объект).
#[tauri::command]
pub fn select_tuning(tuning: TuningSpec, state: State<'_, AppState>) {
    state.select_tuning(tuning);
}

/// Ручная струна (ФТ-15); `null` — вернуться к автоопределению.
#[tauri::command]
pub fn select_string(index: Option<usize>, state: State<'_, AppState>) {
    state.select_string(index);
}

/// Допуск «в строе» в центах (2/3/5).
#[tauri::command]
pub fn set_tolerance(cents: f32, state: State<'_, AppState>) {
    state.set_tolerance(cents);
}

/// Порог входного RMS-гейта (-55 / -45 / -35 dBFS).
#[tauri::command]
pub fn set_gate_db(db: i8, state: State<'_, AppState>) {
    state.set_gate_db(db);
}

/// Чувствительность входного гейта.
#[tauri::command]
pub fn set_sensitivity(sensitivity: Sensitivity, state: State<'_, AppState>) {
    state.set_sensitivity(sensitivity);
}

/// «Низкий диапазон» (5.3): окно 16384 в хроматическом режиме.
#[tauri::command]
pub fn set_low_range(low_range: bool, state: State<'_, AppState>) {
    state.set_low_range(low_range);
}

/// Каподастр / транспозиция в полутонах (-6..=12).
#[tauri::command]
pub fn set_capo(semitones: i8, state: State<'_, AppState>) {
    state.set_capo(semitones);
}

/// Темперация / компенсация строя.
#[tauri::command]
pub fn set_temperament(temperament: Temperament, state: State<'_, AppState>) {
    state.set_temperament(temperament);
}

/// Атомарное применение всей конфигурации движка (P1-1).
#[tauri::command]
pub fn apply_config(config: ConfigDto, state: State<'_, AppState>) -> EffectiveConfig {
    state.apply_config(config)
}

/// Целевые частоты струн с учётом каподастра и темперации — единый расчёт из ядра (P1-2).
#[tauri::command]
pub fn get_string_targets(
    tuning: TuningSpec,
    a4: f64,
    capo: i8,
    temperament: Temperament,
) -> Vec<StringTarget> {
    let t = tuner_core::music::Tuning::from(tuning);
    tuner_core::engine::string_targets(&t, a4.clamp(400.0, 480.0), capo.clamp(-6, 12), temperament)
}

/// Частота MIDI-ноты от заданной A4 — единая формула из ядра (P1-2).
#[tauri::command]
pub fn get_note_hz(midi: u8, a4: f64) -> f64 {
    tuner_core::engine::note_hz(midi, a4.clamp(400.0, 480.0))
}

/// Настройки, переживающие перезапуск (5.2–5.3): файл или дефолт.
#[tauri::command]
pub async fn get_settings(app: AppHandle) -> Result<crate::bridge::SettingsDto, String> {
    log::info!("get_settings");
    tauri::async_runtime::spawn_blocking(move || app.state::<AppState>().settings_dto())
        .await
        .map_err(|e| format!("задача чтения настроек упала: {e}"))
}

/// Сохранение настроек: ошибки возвращаются в UI для показа предупреждения.
#[tauri::command]
pub async fn save_settings(
    settings: crate::bridge::SettingsDto,
    app: AppHandle,
) -> Result<(), String> {
    let lang = settings.language.clone();
    let app_for_io = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        app_for_io.state::<AppState>().save_settings_dto(settings)
    })
    .await
    .map_err(|e| format!("задача сохранения настроек упала: {e}"))??;
    #[cfg(desktop)]
    if app.state::<AppState>().check_menu_language_changed(&lang) {
        if let Err(e) = crate::menu::build(&app, &lang) {
            log::warn!("не удалось обновить меню: {e}");
        }
    }
    #[cfg(not(desktop))]
    let _ = (app, lang);
    Ok(())
}

/// Пользовательские строи из файла (5.6).
#[tauri::command]
pub async fn get_presets(app: AppHandle) -> Result<Vec<crate::bridge::PresetDto>, String> {
    tauri::async_runtime::spawn_blocking(move || app.state::<AppState>().presets_dto())
        .await
        .map_err(|e| format!("задача чтения пресетов упала: {e}"))
}

/// Создать/обновить пользовательский строй; возвращает канонический список с диска.
#[tauri::command]
pub async fn save_preset(
    preset: crate::bridge::PresetDto,
    app: AppHandle,
) -> Result<Vec<crate::bridge::PresetDto>, String> {
    tauri::async_runtime::spawn_blocking(move || app.state::<AppState>().save_preset_dto(preset))
        .await
        .map_err(|e| format!("задача сохранения пресета упала: {e}"))?
}

/// Удалить пользовательский строй по ID; возвращает канонический список с диска.
#[tauri::command]
pub async fn delete_preset(
    id: String,
    app: AppHandle,
) -> Result<Vec<crate::bridge::PresetDto>, String> {
    tauri::async_runtime::spawn_blocking(move || app.state::<AppState>().delete_preset(&id))
        .await
        .map_err(|e| format!("задача удаления пресета упала: {e}"))?
}

/// Список доступных аудиовходов (desktop-only; на Android — пустой список).
#[tauri::command]
pub async fn get_input_devices() -> Result<Vec<String>, String> {
    log::info!("get_input_devices");
    tauri::async_runtime::spawn_blocking(tuner_audio::list_input_devices)
        .await
        .map_err(|e| format!("задача перечисления аудиовходов упала: {e}"))
}

/// Выбор активного аудиовхода (None — системный по умолчанию).
#[tauri::command]
pub fn set_input_device(name: Option<String>, state: State<'_, AppState>) {
    log::info!("set_input_device: {name:?}");
    state.set_input_device(name);
}

/// Диагностическая сводка для копирования в разделе «О программе» (P1-9).
#[tauri::command]
pub async fn get_diagnostics(app: AppHandle) -> Result<DiagnosticsSummary, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let log_dir = app
            .path()
            .app_log_dir()
            .ok()
            .map(|p| p.display().to_string());
        app.state::<AppState>().diagnostics(log_dir)
    })
    .await
    .map_err(|e| format!("задача диагностики упала: {e}"))
}

/// Платформа: "android" | "desktop" по cfg (этап 5, docs/source/07_platform.md §7.1.3).
#[tauri::command]
pub fn platform() -> &'static str {
    if cfg!(target_os = "android") {
        "android"
    } else {
        "desktop"
    }
}

/// Проверка фактического статуса разрешения микрофона (на Android — через Kotlin MicPlugin; на desktop — true).
#[tauri::command]
pub fn has_mic_permission(app: AppHandle) -> Result<bool, String> {
    log::debug!("has_mic_permission");
    #[cfg(target_os = "android")]
    {
        let mic = app.state::<crate::MicHandle>();
        mic.0
            .run_mobile_plugin::<bool>("hasMicPermission", ())
            .map_err(|e| format!("ошибка проверки разрешения: {e}"))
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = app;
        Ok(true)
    }
}

/// Запрос разрешения микрофона (на Android — через Kotlin MicPlugin; на desktop — успех).
#[tauri::command]
pub async fn request_mic(app: AppHandle) -> Result<(), String> {
    log::info!("request_mic");
    #[cfg(target_os = "android")]
    {
        tauri::async_runtime::spawn_blocking(move || {
            let mic = app.state::<crate::MicHandle>();
            mic.0
                .run_mobile_plugin::<()>("requestMic", ())
                .map_err(|e| format!("ошибка запроса микрофона: {e}"))
        })
        .await
        .map_err(|e| format!("задача запроса микрофона упала: {e}"))?
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = app;
        Ok(())
    }
}

/// Открыть системные настройки приложения (на Android — экран разрешений приложения).
#[tauri::command]
pub fn open_app_settings(app: AppHandle) -> Result<(), String> {
    log::debug!("open_app_settings");
    #[cfg(target_os = "android")]
    {
        let mic = app.state::<crate::MicHandle>();
        mic.0
            .run_mobile_plugin::<()>("openAppSettings", ())
            .map_err(|e| format!("ошибка открытия настроек: {e}"))
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = app;
        Ok(())
    }
}

/// Флаг FLAG_KEEP_SCREEN_ON (на Android — через Kotlin MicPlugin; на desktop — заглушка).
#[tauri::command]
pub fn keep_screen_on(enabled: bool, app: AppHandle) -> Result<(), String> {
    log::debug!("keep_screen_on: {enabled}");
    #[cfg(target_os = "android")]
    {
        let mic = app.state::<crate::MicHandle>();
        mic.0
            .run_mobile_plugin::<()>("keepScreenOn", serde_json::json!({ "enabled": enabled }))
            .map_err(|e| format!("ошибка keep_screen_on: {e}"))
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = (enabled, app);
        Ok(())
    }
}

/// Вибрация 20 мс при «в строе» (на Android — через Kotlin MicPlugin; на desktop — заглушка).
#[tauri::command]
pub fn vibrate(app: AppHandle) -> Result<(), String> {
    log::debug!("vibrate");
    #[cfg(target_os = "android")]
    {
        let mic = app.state::<crate::MicHandle>();
        mic.0
            .run_mobile_plugin::<()>("vibrate", ())
            .map_err(|e| format!("ошибка вибрации: {e}"))
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = app;
        Ok(())
    }
}

/// Сохранить экспортированные пользовательские строи в `zerocent-presets[-YYYY-MM-DD].json`
/// в папке «Загрузки» (fallback — каталог данных приложения, в т.ч. при Scoped Storage
/// на Android) и вернуть путь.
#[tauri::command]
pub async fn export_presets_file(
    json: String,
    filename: Option<String>,
    app: AppHandle,
) -> Result<String, String> {
    let safe_name = sanitize_export_filename(filename.as_deref());
    tauri::async_runtime::spawn_blocking(move || {
        let candidates = [app.path().download_dir(), app.path().app_data_dir()];
        let mut last_err = String::from("папка экспорта недоступна");
        for candidate in candidates {
            let Ok(dir) = candidate else {
                continue;
            };
            if let Err(e) = std::fs::create_dir_all(&dir) {
                last_err = format!("не удалось создать папку: {e}");
                continue;
            }
            let path = dir.join(&safe_name);
            match std::fs::write(&path, json.as_bytes()) {
                Ok(()) => return Ok(path.display().to_string()),
                Err(e) => {
                    last_err = format!("не удалось записать файл: {e}");
                }
            }
        }
        Err(last_err)
    })
    .await
    .map_err(|e| format!("задача экспорта упала: {e}"))?
}

fn sanitize_export_filename(raw: Option<&str>) -> String {
    let Some(name) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return "zerocent-presets.json".into();
    };
    let clean: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_' || *c == '.')
        .collect();
    if clean.is_empty() || clean.starts_with('.') || !clean.ends_with(".json") {
        "zerocent-presets.json".into()
    } else {
        clean
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn catalog_has_12_instruments_and_26_tunings() {
        let v = super::get_catalog();
        assert_eq!(v["instruments"].as_array().unwrap().len(), 12);
        assert_eq!(v["tunings"].as_array().unwrap().len(), 26);
        let violin = &v["tunings"][13];
        assert_eq!(violin["id"], "violin_std");
        assert_eq!(violin["name"]["BuiltIn"]["ru"], "Стандарт");
        assert_eq!(violin["strings"][0], 55);
        assert_eq!(violin["built_in"], true);
    }

    #[test]
    fn get_input_devices_returns_list() {
        let devs = tauri::async_runtime::block_on(super::get_input_devices()).unwrap();
        // На desktop перечисление не паникует; на Android это пустой список
        #[cfg(target_os = "android")]
        assert!(devs.is_empty());
        #[cfg(not(target_os = "android"))]
        let _ = devs;
    }

    #[test]
    fn sanitize_export_filename_allows_dated_json_and_blocks_traversal() {
        assert_eq!(
            super::sanitize_export_filename(Some("zerocent-presets-2026-12-11.json")),
            "zerocent-presets-2026-12-11.json"
        );
        assert_eq!(
            super::sanitize_export_filename(Some("../evil.txt")),
            "zerocent-presets.json"
        );
    }
}
