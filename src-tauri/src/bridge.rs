//! Bridge: состояние приложения и синхронизация движка (docs/source/03_architecture.md,
//! 3.5–3.6). Единственное место, где сходятся аудио, состояние и UI.
//!
//! `Channel<TunerState>` уходит в WebView с троттлингом ~60 Гц; сырое аудио
//! через IPC не передаётся. Ошибки устройства — значения [`AudioError`],
//! UI превращает их в состояния `error`/`nopermission`.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use tauri::ipc::Channel;
use tuner_audio::{AudioError, PlatformSource, StateSink, SupervisedCapture, WatchdogConfig};
use tuner_core::engine::{Sensitivity, StringTarget, Temperament, TunerEngine, TunerState};
use tuner_core::music::{InstrumentRegistry, Tuning};

/// Минимальный интервал отправки состояния в WebView: кап ~60 Гц (3.6).
/// Анализатор при 48 кГц даёт ~47 кадров/с — все проходят.
const SEND_MIN_INTERVAL_MS: u64 = 15;

/// Границы опорной частоты (6.5); движок доверяет, но проверяет.
const A4_MIN: f64 = 400.0;
const A4_MAX: f64 = 480.0;

static MONOTONIC_ORIGIN: OnceLock<Instant> = OnceLock::new();

fn now_ms() -> u64 {
    MONOTONIC_ORIGIN
        .get_or_init(Instant::now)
        .elapsed()
        .as_millis() as u64
}

/// Состояние приложения: движок (общий с анализатором), живой захват
/// под наблюдением (7.2.1) и хранилище настроек/пресетов (§5.2).
/// Если каталог конфигурации недоступен, приложение работает, но настройки
/// не переживают перезапуск — это не критичный путь.
pub struct AppState {
    engine: Arc<Mutex<TunerEngine>>,
    capture: Mutex<Option<Arc<SupervisedCapture<PlatformSource>>>>,
    capture_gen: AtomicU64,
    store: Mutex<Option<tuner_storage::Store>>,
    cached_settings: Mutex<tuner_storage::Settings>,
    input_device: Arc<Mutex<Option<String>>>,
    menu_language: Mutex<String>,
}

/// DTO строя для команды `select_tuning` и `apply_config`: UI присылает объект каталога
/// (встроенный или пользовательский), движку нужны только струны и привязка.
/// `name`/`built_in` в JSON игнорируются: имя — вопрос отображения, не DSP.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize, ts_rs::TS)]
pub struct TuningSpec {
    pub id: String,
    pub instrument_id: String,
    pub strings: Vec<u8>,
}

impl From<TuningSpec> for Tuning {
    fn from(spec: TuningSpec) -> Self {
        Tuning {
            id: spec.id,
            instrument_id: spec.instrument_id,
            name: tuner_core::music::LocalizedName::Custom(String::new()),
            strings: spec.strings,
            built_in: false,
        }
    }
}

impl AppState {
    /// Дефолт: гитара Standard E, A4 440, допуск 3, обычная чувствительность.
    /// Реальная частота дискретизации придёт при старте захвата.
    pub fn new() -> Self {
        let registry = InstrumentRegistry::new();
        let guitar = registry
            .tuning("guitar", "standard_e")
            .expect("standard_e есть в реестре")
            .clone();
        let engine = TunerEngine::new(
            tuner_core::engine::EngineConfig {
                tuning: Some(guitar),
                a4: 440.0,
                tolerance_cents: 3.0,
                gate_db: -45.0,
                sensitivity: Sensitivity::Normal,
                manual_string: None,
                capo: 0,
                temperament: Temperament::Equal,
                low_range: false,
                hold_ms: tuner_core::engine::DEFAULT_HOLD_MS,
            },
            48_000,
        );
        Self {
            engine: Arc::new(Mutex::new(engine)),
            capture: Mutex::new(None),
            capture_gen: AtomicU64::new(0),
            store: Mutex::new(None),
            cached_settings: Mutex::new(tuner_storage::Settings::default()),
            input_device: Arc::new(Mutex::new(None)),
            menu_language: Mutex::new("ru".into()),
        }
    }

    /// Подключает хранилище (вызывается из setup, когда известен каталог).
    pub fn set_store(&self, store: tuner_storage::Store) -> String {
        let settings = store.load_settings();
        let lang = match settings.language {
            tuner_storage::Language::En => "en".to_string(),
            _ => "ru".to_string(),
        };
        *self.input_device.lock().expect("input_device") = settings.input_device.clone();
        *self.cached_settings.lock().expect("cached_settings") = settings;
        *self.menu_language.lock().expect("menu_language") = lang.clone();
        *self.store.lock().expect("store") = Some(store);
        lang
    }

    /// Запускает захват под наблюдением (7.2.1): кольцо → cpal → анализатор
    /// → `sink`; тишина дольше секунды или ошибка потока — переоткрытие.
    /// Повторный вызов переоткрывает микрофон (смена разрешения — 4.7).
    ///
    /// Мьютекс `capture` не удерживается во время `SupervisedCapture::spawn`
    /// (где может открыться системный TCC-диалог), чтобы `stop()` при закрытии
    /// окна не блокировался.
    pub fn start_capture(&self, sink: StateSink) -> Result<(), AudioError> {
        let (my_gen, previous) = {
            let mut slot = self.capture.lock().expect("capture");
            let gen = self.capture_gen.fetch_add(1, Ordering::AcqRel) + 1;
            (gen, slot.take())
        };
        if let Some(previous) = previous {
            previous.stop();
        }

        #[cfg(not(target_os = "android"))]
        let make_source: tuner_audio::watchdog::SourceFactory<PlatformSource> = {
            let slot = Arc::clone(&self.input_device);
            Arc::new(move || PlatformSource::with_input(slot.lock().expect("input_device").clone()))
        };
        #[cfg(target_os = "android")]
        let make_source: tuner_audio::watchdog::SourceFactory<PlatformSource> =
            Arc::new(PlatformSource::new);

        let capture = SupervisedCapture::spawn(
            Arc::clone(&self.engine),
            make_source,
            sink,
            WatchdogConfig::default(),
        )?;

        let mut slot = self.capture.lock().expect("capture");
        if self.capture_gen.load(Ordering::Acquire) != my_gen {
            drop(slot);
            capture.stop();
            return Ok(());
        }
        *slot = Some(capture);
        Ok(())
    }

    /// Останавливает захват: источник, анализатор, наблюдатель
    /// (3.6: окно отдельно от аудио; закрытие окна зовёт то же).
    pub fn stop(&self) {
        let prev = {
            let mut slot = self.capture.lock().expect("capture");
            self.capture_gen.fetch_add(1, Ordering::AcqRel);
            slot.take()
        };
        if let Some(capture) = prev {
            capture.stop();
        }
    }

    /// Смена конфига движка под замком: одна точка входа для команд.
    fn with_config(&self, update: impl FnOnce(&mut tuner_core::engine::EngineConfig)) {
        let mut engine = self.engine.lock().expect("engine");
        let mut config = engine.config().clone();
        update(&mut config);
        engine.set_config(config);
    }

    /// Опорная частота A4: границы 400–480 (6.5).
    pub fn set_reference(&self, hz: f64) {
        let hz = hz.clamp(A4_MIN, A4_MAX);
        self.with_config(|c| c.a4 = hz);
    }

    /// Инструмент: первый строй из реестра; хроматика — строй `None` (D-6).
    /// Неизвестный ID игнорируется. Выбранная струна сбрасывается.
    pub fn select_instrument(&self, id: &str) {
        let registry = InstrumentRegistry::new();
        if id != "chromatic" && !registry.instruments().iter().any(|i| i.id == id) {
            return;
        }
        let tuning = if id == "chromatic" {
            None
        } else {
            registry.tunings_for(id).first().map(|t| (*t).clone())
        };
        self.with_config(|c| {
            c.tuning = tuning;
            c.manual_string = None;
        });
    }

    /// Строй целиком (встроенный или пользовательский): UI передаёт объект,
    /// отдельного реестра пользовательских строёв в bridge нет (4B — storage).
    pub fn select_tuning(&self, spec: TuningSpec) {
        self.with_config(|c| {
            c.tuning = Some(Tuning::from(spec));
            c.manual_string = None;
        });
    }

    /// Ручная струна (ФТ-15): `None` — автоопределение с гистерезисом.
    pub fn select_string(&self, index: Option<usize>) {
        self.with_config(|c| c.manual_string = index);
    }

    /// Допуск «в строе» в центах (2/3/5; defensive clamp).
    pub fn set_tolerance(&self, cents: f32) {
        let cents = cents.clamp(0.5, 10.0);
        self.with_config(|c| c.tolerance_cents = cents);
    }

    /// Порог входного RMS-гейта (-55 / -45 / -35 dBFS).
    pub fn set_gate_db(&self, db: i8) {
        let db = match db {
            -55 | -45 | -35 => db,
            _ => -45,
        };
        self.with_config(|c| c.gate_db = f32::from(db));
    }

    /// Чувствительность входного гейта.
    pub fn set_sensitivity(&self, sensitivity: Sensitivity) {
        self.with_config(|c| c.sensitivity = sensitivity);
    }

    /// «Низкий диапазон»: окно хроматического режима (4.2.3).
    pub fn set_low_range(&self, low_range: bool) {
        self.with_config(|c| c.low_range = low_range);
    }

    /// Каподастр / транспозиция в полутонах (-6..=12).
    pub fn set_capo(&self, semitones: i8) {
        let capo = semitones.clamp(-6, 12);
        self.with_config(|c| c.capo = capo);
    }

    /// Темперация / компенсация строя.
    pub fn set_temperament(&self, temperament: Temperament) {
        self.with_config(|c| c.temperament = temperament);
    }

    /// Атомарное применение всей конфигурации движка под одной блокировкой (P1-1).
    pub fn apply_config(&self, dto: ConfigDto) -> EffectiveConfig {
        let reference_hz = if dto.reference_hz.is_finite() {
            dto.reference_hz.clamp(A4_MIN, A4_MAX)
        } else {
            440.0
        };
        let tolerance_cents = if dto.tolerance_cents.is_finite() {
            dto.tolerance_cents.clamp(0.5, 10.0)
        } else {
            3.0
        };
        let gate_db = match dto.gate_db {
            -55 | -45 | -35 => dto.gate_db,
            _ => -45,
        };
        let capo = dto.capo.clamp(-6, 12);
        let tuning = dto.tuning.map(Tuning::from);
        let manual_string = match (dto.manual_string, tuning.as_ref()) {
            (Some(idx), Some(t)) if idx < t.strings.len() => Some(idx),
            _ => None,
        };

        let mut engine = self.engine.lock().expect("engine");
        let mut cfg = engine.config().clone();
        cfg.tuning = tuning;
        cfg.a4 = reference_hz;
        cfg.tolerance_cents = tolerance_cents;
        cfg.gate_db = f32::from(gate_db);
        cfg.sensitivity = dto.sensitivity;
        cfg.low_range = dto.low_range;
        cfg.capo = capo;
        cfg.temperament = dto.temperament;
        cfg.manual_string = manual_string;
        engine.set_config(cfg);

        let effective_cfg = engine.config();
        let window = engine.window();
        let string_targets = match effective_cfg.tuning.as_ref() {
            Some(t) => tuner_core::engine::string_targets(
                t,
                effective_cfg.a4,
                effective_cfg.capo,
                effective_cfg.temperament,
            ),
            None => Vec::new(),
        };

        EffectiveConfig {
            reference_hz: effective_cfg.a4,
            tolerance_cents: effective_cfg.tolerance_cents,
            gate_db,
            capo: effective_cfg.capo,
            manual_string: effective_cfg.manual_string,
            window,
            string_targets,
        }
    }

    /// Короткая диагностическая сводка для копирования в разделе «О программе» (P1-9).
    pub fn diagnostics(&self, log_dir: Option<String>) -> DiagnosticsSummary {
        let listening = self.capture.lock().expect("capture").is_some();
        let input_device = self.input_device.lock().expect("input_device").clone();
        let (settings_read_only, presets_read_only) = {
            let store = self.store.lock().expect("store");
            store
                .as_ref()
                .map(|s| (s.is_settings_read_only(), s.is_presets_read_only()))
                .unwrap_or((false, false))
        };
        let (tuning_id, reference_hz, window) = {
            let engine = self.engine.lock().expect("engine");
            let cfg = engine.config();
            (
                cfg.tuning.as_ref().map(|t| t.id.clone()),
                cfg.a4,
                engine.window(),
            )
        };
        DiagnosticsSummary {
            version: env!("CARGO_PKG_VERSION").to_string(),
            platform: if cfg!(target_os = "android") {
                "android".into()
            } else {
                std::env::consts::OS.into()
            },
            listening,
            input_device,
            log_dir,
            settings_read_only,
            presets_read_only,
            tuning_id,
            reference_hz,
            window,
        }
    }
}

/// Полная конфигурация движка для атомарного применения (P1-1).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
pub struct ConfigDto {
    pub tuning: Option<TuningSpec>,
    pub reference_hz: f64,
    pub tolerance_cents: f32,
    pub gate_db: i8,
    pub sensitivity: Sensitivity,
    pub low_range: bool,
    pub capo: i8,
    pub temperament: Temperament,
    pub manual_string: Option<usize>,
}

/// Нормализованная конфигурация, фактически применённая движком.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
pub struct EffectiveConfig {
    pub reference_hz: f64,
    pub tolerance_cents: f32,
    pub gate_db: i8,
    pub capo: i8,
    pub manual_string: Option<usize>,
    pub window: usize,
    pub string_targets: Vec<StringTarget>,
}

/// Диагностическая сводка состояния приложения без персональных данных.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticsSummary {
    pub version: String,
    pub platform: String,
    pub listening: bool,
    pub input_device: Option<String>,
    pub log_dir: Option<String>,
    pub settings_read_only: bool,
    pub presets_read_only: bool,
    pub tuning_id: Option<String>,
    pub reference_hz: f64,
    pub window: usize,
}

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}

fn default_gate_db() -> i8 {
    -45
}

/// Настройки для UI (camelCase-поля, lowercase-значения — так устроен
/// `ui/src/lib/types.ts`): зеркало `tuner_storage::Settings` (§5.3).
/// `schema_version` живёт только в файле, через UI не ходит.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
pub struct SettingsDto {
    pub reference_hz: f64,
    pub instrument_id: String,
    pub tuning_id: Option<String>,
    pub notation: String,
    pub theme: String,
    pub language: String,
    pub haptics: bool,
    pub sound: bool,
    pub tolerance_cents: u8,
    #[serde(default = "default_gate_db")]
    pub gate_db: i8,
    pub sensitivity: String,
    pub low_range: bool,
    pub big_type: bool,
    #[serde(default)]
    pub strobe: bool,
    #[serde(default)]
    pub capo: i8,
    #[serde(default)]
    pub temperament: String,
    #[serde(default)]
    pub auto_advance: bool,
    pub onboarding_done: bool,
    #[serde(default)]
    pub input_device: Option<String>,
}

impl From<tuner_storage::Settings> for SettingsDto {
    fn from(s: tuner_storage::Settings) -> Self {
        Self {
            reference_hz: s.reference_hz,
            instrument_id: s.instrument_id,
            tuning_id: s.tuning_id,
            notation: match s.notation {
                tuner_storage::Notation::Solfeggio => "solfeggio".into(),
                _ => "latin".into(),
            },
            theme: match s.theme {
                tuner_storage::Theme::Light => "light".into(),
                tuner_storage::Theme::Dark => "dark".into(),
                _ => "system".into(),
            },
            language: match s.language {
                tuner_storage::Language::En => "en".into(),
                _ => "ru".into(),
            },
            haptics: s.haptics,
            sound: s.sound,
            tolerance_cents: s.tolerance_cents,
            gate_db: s.gate_db,
            sensitivity: match s.sensitivity {
                tuner_storage::Sensitivity::Low => "low".into(),
                tuner_storage::Sensitivity::High => "high".into(),
                _ => "normal".into(),
            },
            low_range: s.low_range,
            big_type: s.big_type,
            strobe: s.strobe,
            capo: s.capo,
            temperament: match s.temperament {
                tuner_storage::Temperament::Sweetened => "sweetened".into(),
                tuner_storage::Temperament::JustFifths => "just_fifths".into(),
                _ => "equal".into(),
            },
            auto_advance: s.auto_advance,
            onboarding_done: s.onboarding_done,
            input_device: s.input_device,
        }
    }
}

impl From<SettingsDto> for tuner_storage::Settings {
    fn from(dto: SettingsDto) -> Self {
        // Незнакомые значения UI → дефолт; `sanitize` всё равно подстрахует.
        Self {
            schema_version: tuner_storage::SCHEMA_VERSION,
            reference_hz: dto.reference_hz,
            instrument_id: dto.instrument_id,
            tuning_id: dto.tuning_id,
            notation: match dto.notation.as_str() {
                "solfeggio" => tuner_storage::Notation::Solfeggio,
                _ => tuner_storage::Notation::Latin,
            },
            theme: match dto.theme.as_str() {
                "light" => tuner_storage::Theme::Light,
                "dark" => tuner_storage::Theme::Dark,
                _ => tuner_storage::Theme::System,
            },
            language: match dto.language.as_str() {
                "en" => tuner_storage::Language::En,
                _ => tuner_storage::Language::Ru,
            },
            haptics: dto.haptics,
            sound: dto.sound,
            tolerance_cents: dto.tolerance_cents,
            gate_db: dto.gate_db,
            sensitivity: match dto.sensitivity.as_str() {
                "low" => tuner_storage::Sensitivity::Low,
                "high" => tuner_storage::Sensitivity::High,
                _ => tuner_storage::Sensitivity::Normal,
            },
            low_range: dto.low_range,
            big_type: dto.big_type,
            strobe: dto.strobe,
            capo: dto.capo,
            temperament: match dto.temperament.as_str() {
                "sweetened" => tuner_storage::Temperament::Sweetened,
                "just_fifths" => tuner_storage::Temperament::JustFifths,
                _ => tuner_storage::Temperament::Equal,
            },
            auto_advance: dto.auto_advance,
            onboarding_done: dto.onboarding_done,
            input_device: dto.input_device,
        }
    }
}

/// Пользовательский строй для UI (§5.6): имя — плоская строка,
/// `built_in` у пресетов всегда false, UI оборачивает имя в `Custom`.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
pub struct PresetDto {
    pub id: String,
    pub instrument_id: String,
    pub name: String,
    pub strings: Vec<u8>,
}

impl From<tuner_storage::PresetRecord> for PresetDto {
    fn from(p: tuner_storage::PresetRecord) -> Self {
        Self {
            id: p.id,
            instrument_id: p.instrument_id,
            name: p.name,
            strings: p.strings,
        }
    }
}

impl From<PresetDto> for tuner_storage::PresetRecord {
    fn from(dto: PresetDto) -> Self {
        Self {
            id: dto.id,
            instrument_id: dto.instrument_id,
            name: dto.name,
            strings: dto.strings,
            built_in: false,
        }
    }
}

impl AppState {
    /// Настройки для UI: из кеша / файла — чтение не падает никогда.
    pub fn settings_dto(&self) -> SettingsDto {
        let store = self.store.lock().expect("store");
        match store.as_ref() {
            Some(store) => {
                let loaded = store.load_settings();
                *self.cached_settings.lock().expect("cached_settings") = loaded.clone();
                loaded.into()
            }
            None => self
                .cached_settings
                .lock()
                .expect("cached_settings")
                .clone()
                .into(),
        }
    }

    /// Сохранение настроек: ошибки логируются и возвращаются UI для баннера.
    pub fn save_settings_dto(&self, dto: SettingsDto) -> Result<(), String> {
        *self.input_device.lock().expect("input_device") = dto.input_device.clone();
        let settings = tuner_storage::Settings::from(dto).sanitize();
        *self.cached_settings.lock().expect("cached_settings") = settings.clone();
        let store = self.store.lock().expect("store");
        let Some(store) = store.as_ref() else {
            log::warn!("хранилище недоступно: настройки не сохранены");
            return Ok(());
        };
        if let Err(e) = store.save_settings(&settings) {
            log::warn!("настройки не сохранены: {e}");
            return Err(e.to_string());
        }
        Ok(())
    }

    /// Возвращает `true`, если язык нативного меню изменился и меню нужно пересобрать.
    pub fn check_menu_language_changed(&self, lang: &str) -> bool {
        let normalized = if lang == "en" { "en" } else { "ru" };
        let mut slot = self.menu_language.lock().expect("menu_language");
        if *slot == normalized {
            false
        } else {
            *slot = normalized.to_string();
            true
        }
    }

    /// Слот активного аудиовхода.
    pub fn set_input_device(&self, name: Option<String>) {
        *self.input_device.lock().expect("input_device") = name;
    }

    #[cfg(test)]
    pub fn input_device(&self) -> Option<String> {
        self.input_device.lock().expect("input_device").clone()
    }

    /// Пользовательские строи для UI; нет хранилища — пусто.
    pub fn presets_dto(&self) -> Vec<PresetDto> {
        let store = self.store.lock().expect("store");
        match store.as_ref() {
            Some(store) => store.load_presets().into_iter().map(Into::into).collect(),
            None => Vec::new(),
        }
    }

    /// Создать/обновить пресет и вернуть канонический список пресетов с диска.
    pub fn save_preset_dto(&self, dto: PresetDto) -> Result<Vec<PresetDto>, String> {
        let store = self.store.lock().expect("store");
        let Some(store) = store.as_ref() else {
            log::warn!("хранилище недоступно: пресет не сохранён");
            return Err("хранилище настроек недоступно".into());
        };
        let record = tuner_storage::PresetRecord::from(dto);
        let mut presets = store.load_presets();
        match presets.iter().position(|p| p.id == record.id) {
            Some(i) => presets[i] = record,
            None => presets.push(record),
        }
        store.save_presets(&presets).map_err(|e| {
            log::warn!("пресет не сохранён: {e}");
            e.to_string()
        })?;
        Ok(presets.into_iter().map(Into::into).collect())
    }

    /// Удалить пресет по ID и вернуть канонический список пресетов с диска.
    pub fn delete_preset(&self, id: &str) -> Result<Vec<PresetDto>, String> {
        let store = self.store.lock().expect("store");
        let Some(store) = store.as_ref() else {
            log::warn!("хранилище недоступно: пресет не удалён");
            return Err("хранилище настроек недоступно".into());
        };
        let mut presets = store.load_presets();
        let before = presets.len();
        presets.retain(|p| p.id != id);
        if presets.len() != before {
            store.save_presets(&presets).map_err(|e| {
                log::warn!("пресеты не сохранены: {e}");
                e.to_string()
            })?;
        }
        Ok(presets.into_iter().map(Into::into).collect())
    }
}

/// Состояния в WebView через `Channel`: троттлинг ≥ 15 мс (кап ~60 Гц, 3.6),
/// сырое аудио через IPC не идёт. Замер — атомарный: sink общий для
/// переоткрытий потока, поэтомуFn, не FnMut.
pub fn channel_sink(channel: Channel<TunerState>) -> StateSink {
    let last_sent_ms = AtomicU64::new(0);
    Arc::new(move |state: TunerState| {
        let now = now_ms();
        let last = last_sent_ms.load(Ordering::Relaxed);
        if last == 0 || now.saturating_sub(last) >= SEND_MIN_INTERVAL_MS {
            last_sent_ms.store(now, Ordering::Relaxed);
            let _ = channel.send(state);
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tuner_core::engine::EngineConfig;

    fn config(state: &AppState) -> EngineConfig {
        state.engine.lock().unwrap().config().clone()
    }

    #[test]
    fn default_is_guitar_standard_440() {
        let state = AppState::new();
        let c = config(&state);
        assert_eq!(c.tuning.as_ref().unwrap().id, "standard_e");
        assert!((c.a4 - 440.0).abs() < 1e-9);
        assert_eq!(c.tolerance_cents, 3.0);
        assert_eq!(c.sensitivity, Sensitivity::Normal);
        assert_eq!(c.manual_string, None);
        assert!(state.capture.lock().unwrap().is_none());
    }

    #[test]
    fn reference_clamped_to_400_480() {
        let state = AppState::new();
        state.set_reference(442.0);
        assert!((config(&state).a4 - 442.0).abs() < 1e-9);
        state.set_reference(999.0);
        assert!((config(&state).a4 - 480.0).abs() < 1e-9);
        state.set_reference(300.0);
        assert!((config(&state).a4 - 400.0).abs() < 1e-9);
    }

    #[test]
    fn instrument_switch_resets_string_and_tuning() {
        let state = AppState::new();
        state.select_string(Some(2));
        state.select_instrument("violin");
        let c = config(&state);
        assert_eq!(c.manual_string, None);
        assert_eq!(c.tuning.as_ref().unwrap().id, "violin_std");

        // Хроматика: строя нет, струн нет (D-6).
        state.select_instrument("chromatic");
        assert!(config(&state).tuning.is_none());

        // Неизвестный инструмент не ломает состояние.
        state.select_instrument("no-such-instrument");
        assert!(config(&state).tuning.is_none());
    }

    #[test]
    fn custom_tuning_object_overrides() {
        let state = AppState::new();
        let spec = TuningSpec {
            id: "custom.1".into(),
            instrument_id: "domra".into(),
            strings: vec![55, 62, 69],
        };
        state.select_tuning(spec);
        let c = config(&state);
        assert_eq!(c.tuning.as_ref().unwrap().strings, vec![55, 62, 69]);
        // Окно по нижней ноте: G3 ≥ E2 → 4096.
        assert_eq!(state.engine.lock().unwrap().window(), 4096);
    }

    #[test]
    fn tolerance_and_sensitivity_update_engine() {
        let state = AppState::new();
        state.set_tolerance(5.0);
        assert_eq!(config(&state).tolerance_cents, 5.0);
        state.set_tolerance(100.0); // clamp
        assert_eq!(config(&state).tolerance_cents, 10.0);
        state.set_sensitivity(Sensitivity::High);
        assert_eq!(config(&state).sensitivity, Sensitivity::High);
    }

    #[test]
    fn stop_on_fresh_state_is_noop() {
        let state = AppState::new();
        state.stop();
        assert!(state.capture.lock().unwrap().is_none());
        // Повторный stop — тоже без паники.
        state.stop();
    }

    #[test]
    fn select_string_toggles_manual() {
        let state = AppState::new();
        state.select_string(Some(1));
        assert_eq!(config(&state).manual_string, Some(1));
        state.select_string(None);
        assert_eq!(config(&state).manual_string, None);
    }

    /// Полный цикл настроек через DTO и реальное хранилище во временном каталоге.
    #[test]
    fn settings_round_trip_via_dto_and_store() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = AppState::new();
        state.set_store(tuner_storage::Store::open(dir.path()).expect("store"));
        assert_eq!(
            state.settings_dto(),
            SettingsDto::from(tuner_storage::Settings::default())
        );

        let mut dto = state.settings_dto();
        dto.reference_hz = 442.0;
        dto.instrument_id = "bass".into();
        dto.tuning_id = Some("bass5".into());
        dto.language = "en".into();
        dto.theme = "light".into();
        dto.notation = "solfeggio".into();
        dto.tolerance_cents = 5;
        dto.sensitivity = "high".into();
        dto.low_range = true;
        dto.big_type = true;
        dto.onboarding_done = true;
        dto.input_device = Some("AirPods".into());
        assert!(state.save_settings_dto(dto.clone()).is_ok());
        assert_eq!(state.settings_dto(), dto, "файл переживает запись и чтение");
        assert_eq!(state.input_device().as_deref(), Some("AirPods"));

        state.set_input_device(None);
        assert_eq!(state.input_device(), None);
    }

    #[test]
    fn presets_crud_via_dto_and_store() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = AppState::new();
        state.set_store(tuner_storage::Store::open(dir.path()).expect("store"));
        let preset = PresetDto {
            id: "custom.1".into(),
            instrument_id: "domra".into(),
            name: "Мой".into(),
            strings: vec![64, 69, 74],
        };
        let saved = state.save_preset_dto(preset.clone()).expect("save");
        assert_eq!(saved, vec![preset.clone()]);
        assert_eq!(state.presets_dto(), vec![preset.clone()]);
        // Обновление по ID не плодит дубликаты.
        let mut edited = preset.clone();
        edited.strings = vec![55, 62, 69];
        let updated = state.save_preset_dto(edited.clone()).expect("update");
        assert_eq!(updated, vec![edited.clone()]);
        assert_eq!(state.presets_dto(), vec![edited.clone()]);
        // Удаление.
        let after_del = state.delete_preset(&edited.id).expect("delete");
        assert!(after_del.is_empty());
        assert!(state.presets_dto().is_empty());
        // Удаление несуществующего — не паника и не запись файла.
        let after_noop = state.delete_preset("custom.nothing").expect("noop delete");
        assert!(after_noop.is_empty());
        assert!(state.presets_dto().is_empty());
    }

    #[test]
    fn save_preset_dto_rejects_invalid_and_over_limit() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = AppState::new();
        state.set_store(tuner_storage::Store::open(dir.path()).expect("store"));
        // Невалидный пресет отклоняется с ошибкой
        assert!(state
            .save_preset_dto(PresetDto {
                id: "bad".into(),
                instrument_id: "guitar".into(),
                name: "x".into(),
                strings: vec![40],
            })
            .is_err());

        // Лимит 20 пресетов на инструмент: 21-й отклоняется с ошибкой
        for i in 0..20 {
            state
                .save_preset_dto(PresetDto {
                    id: format!("custom.{i}"),
                    instrument_id: "guitar".into(),
                    name: format!("P{i}"),
                    strings: vec![40, 45, 50],
                })
                .expect("up to 20 ok");
        }
        assert!(state
            .save_preset_dto(PresetDto {
                id: "custom.20".into(),
                instrument_id: "guitar".into(),
                name: "P20".into(),
                strings: vec![40, 45, 50],
            })
            .is_err());
        assert_eq!(state.presets_dto().len(), 20);
    }

    /// Нет хранилища (каталог недоступен) — приложение работает: дефолты,
    /// сохранение пресета честно возвращает ошибку, ничего не падает.
    #[test]
    fn storage_degrades_gracefully_without_store() {
        let state = AppState::new();
        assert_eq!(
            state.settings_dto(),
            SettingsDto::from(tuner_storage::Settings::default())
        );
        assert!(state.save_settings_dto(state.settings_dto()).is_ok());
        assert!(state.presets_dto().is_empty());
        assert!(state
            .save_preset_dto(PresetDto {
                id: "custom.x".into(),
                instrument_id: "guitar".into(),
                name: "Мой".into(),
                strings: vec![64],
            })
            .is_err());
        assert!(state.delete_preset("custom.x").is_err());
        assert!(state.presets_dto().is_empty());
    }

    #[test]
    fn save_settings_dto_propagates_newer_schema_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            dir.path().join("settings.json"),
            r#"{"schema_version":99,"reference_hz":440.0}"#,
        )
        .unwrap();
        let state = AppState::new();
        state.set_store(tuner_storage::Store::open(dir.path()).expect("store"));
        let res = state.save_settings_dto(state.settings_dto());
        assert!(res.is_err());
    }

    #[test]
    fn apply_config_updates_atomically_and_clamps() {
        let state = AppState::new();
        let effective = state.apply_config(ConfigDto {
            tuning: Some(TuningSpec {
                id: "guitar_std".into(),
                instrument_id: "guitar".into(),
                strings: vec![40, 45, 50, 55, 59, 64],
            }),
            reference_hz: 999.0,
            tolerance_cents: 100.0,
            gate_db: -42,
            sensitivity: Sensitivity::High,
            low_range: false,
            capo: 20,
            temperament: Temperament::Sweetened,
            manual_string: Some(12),
        });
        assert!((effective.reference_hz - 480.0).abs() < 1e-9);
        assert_eq!(effective.tolerance_cents, 10.0);
        assert_eq!(effective.gate_db, -45);
        assert_eq!(effective.capo, 12);
        assert_eq!(effective.manual_string, None);
        // Минимальная струна E2 (40) с каподастром +12 даёт E3 (52) -> окно 4096.
        assert_eq!(effective.window, 4096);
        assert_eq!(effective.string_targets.len(), 6);
    }

    fn render_ts_bindings() -> String {
        use ts_rs::TS;
        let cfg = ts_rs::Config::default();
        fn strip_decl(s: String) -> String {
            s.lines()
                .filter(|l| {
                    let t = l.trim_start();
                    !t.starts_with("//") && !t.starts_with("import type ") && !t.is_empty()
                })
                .collect::<Vec<_>>()
                .join("\n")
        }
        let decls = [
            strip_decl(tuner_core::engine::TunerKind::export_to_string(&cfg).unwrap()),
            strip_decl(tuner_core::engine::Sensitivity::export_to_string(&cfg).unwrap()),
            strip_decl(tuner_core::engine::Temperament::export_to_string(&cfg).unwrap()),
            strip_decl(tuner_core::engine::StringTarget::export_to_string(&cfg).unwrap()),
            strip_decl(tuner_core::engine::TunerState::export_to_string(&cfg).unwrap()),
            strip_decl(TuningSpec::export_to_string(&cfg).unwrap()),
            strip_decl(SettingsDto::export_to_string(&cfg).unwrap()),
            strip_decl(PresetDto::export_to_string(&cfg).unwrap()),
            strip_decl(ConfigDto::export_to_string(&cfg).unwrap()),
            strip_decl(EffectiveConfig::export_to_string(&cfg).unwrap()),
            strip_decl(DiagnosticsSummary::export_to_string(&cfg).unwrap()),
        ];
        format!(
            "// Generated by ts-rs from Rust contracts. Update with:\n// UPDATE_BINDINGS=1 cargo test -p app ts_bindings\n\n{}\n",
            decls.join("\n\n")
        )
    }

    #[test]
    fn ts_bindings() {
        let generated = render_ts_bindings();
        let path =
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../ui/src/lib/bindings.ts");
        if std::env::var_os("UPDATE_BINDINGS").is_some() {
            std::fs::write(&path, &generated).expect("write bindings.ts");
        } else {
            let existing = std::fs::read_to_string(&path).unwrap_or_else(|e| {
                panic!(
                    "не найден {}: {e}. Сгенерируйте через UPDATE_BINDINGS=1 cargo test -p app ts_bindings",
                    path.display()
                )
            });
            assert_eq!(
                existing, generated,
                "bindings.ts устарел; обновите: UPDATE_BINDINGS=1 cargo test -p app ts_bindings"
            );
        }
    }

    #[test]
    fn e2e_persistence_and_dsp_pipeline() {
        let dir = tempfile::tempdir().expect("tempdir");

        // Сессия 1: создаём пользовательский строй, применяем конфиг, прогоняем реальную синусоиду E2, сохраняем настройки.
        {
            let store = tuner_storage::Store::open(dir.path()).expect("store1");
            let state = AppState::new();
            assert_eq!(state.set_store(store), "ru");

            let preset = PresetDto {
                id: "custom.dadgad".into(),
                instrument_id: "guitar".into(),
                name: "DADGAD".into(),
                strings: vec![38, 45, 50, 55, 57, 62],
            };
            let saved_presets = state.save_preset_dto(preset.clone()).expect("save preset");
            assert_eq!(saved_presets.len(), 1);

            let eff = state.apply_config(ConfigDto {
                tuning: Some(TuningSpec {
                    id: preset.id.clone(),
                    instrument_id: preset.instrument_id.clone(),
                    strings: preset.strings.clone(),
                }),
                reference_hz: 440.0,
                tolerance_cents: 3.0,
                gate_db: -45,
                sensitivity: Sensitivity::Normal,
                low_range: false,
                capo: 0,
                temperament: Temperament::Equal,
                manual_string: None,
            });
            assert_eq!(eff.window, 8192);
            assert_eq!(eff.string_targets.len(), 6);

            // Прогоняем серию синусоидальных кадров 73.42 Гц (D2, 6-я струна DADGAD) через TunerEngine.
            let mut engine = state.engine.lock().expect("engine");
            let fs = 48_000u32;
            let win = engine.window();
            let mut frame = vec![0f32; win];
            let mut out = TunerState {
                kind: tuner_core::engine::TunerKind::Silent,
                f0: None,
                cents: None,
                clarity: 0.0,
                db: -180.0,
                note_midi: None,
                target_hz: None,
                string_indices: Vec::with_capacity(8),
            };
            let mut phase = 0f64;
            let dphi = 2.0 * std::f64::consts::PI * 73.41619 / f64::from(fs);
            for _ in 0..16 {
                for s in &mut frame {
                    *s = (phase.sin() as f32) * 0.25;
                    phase += dphi;
                }
                engine.process_frame_into(&mut frame, fs, 1024, &mut out);
            }
            assert_eq!(out.note_midi, Some(38));
            assert_eq!(out.string_indices, vec![0]);

            let mut settings = state.settings_dto();
            settings.instrument_id = "guitar".into();
            settings.tuning_id = Some(preset.id);
            settings.reference_hz = 442.0;
            settings.language = "en".into();
            state.save_settings_dto(settings).expect("save settings");
        }

        // Сессия 2: открываем тот же каталог с диска — пресет, настройки и язык восстанавливаются.
        let store2 = tuner_storage::Store::open(dir.path()).expect("store2");
        let state2 = AppState::new();
        assert_eq!(state2.set_store(store2), "en");
        let loaded_settings = state2.settings_dto();
        assert_eq!(loaded_settings.tuning_id.as_deref(), Some("custom.dadgad"));
        assert!((loaded_settings.reference_hz - 442.0).abs() < 1e-9);
        assert_eq!(state2.presets_dto().len(), 1);
        assert_eq!(state2.presets_dto()[0].name, "DADGAD");
    }
}
