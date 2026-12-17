//! Движок тюнера (docs/source/03_architecture.md, 3.5; 04_dsp.md, 4.4).
//!
//! Оркестрация кадра: детектор → сглаживание → выбор струны → «в строе».
//! Не знает про аудио-колбэки, Tauri и UI: на входе кадр `f32`, на выходе
//! [`TunerState`] для IPC. Состояния `Error`/`NoPermission` — это ошибки
//! аудио-слоя, не движка: их подставляют bridge и watchdog (`tuner-audio`) из `AudioError`.

use crate::dsp::{level_db, DetectorConfig, Estimate, PitchDetector, SmoothingFilter, GATE_DB};
use crate::music::{note, Tuning};

/// Шаг между кадрами (отсчёты, 4.2.1): ~47 обновлений/с при 48 кГц.
/// Анализатор читает ring buffer с этим шагом независимо от размера окна.
pub const HOP: usize = 1024;

/// Удержание «в строе» (мс, ФТ-07, 4.2.1).
const INTUNE_HOLD_MS: f32 = 250.0;
/// Гистерезис автоопределения: выигрыш новой струны для переключения (4.3.6).
const SWITCH_WIN_CENTS: f32 = 10.0;
/// Выход из текущей струны по отклонению (4.3.6).
const SWITCH_LEAVE_CENTS: f32 = 60.0;
/// «Чужая нота» в ручном режиме: дальше половины полутона (4.7).
const FOREIGN_CENTS: f32 = 50.0;

/// Состояние тюнера для UI (4.4). Сериализуется в camelCase — как ожидает Svelte.
#[derive(Clone, Debug, PartialEq, serde::Serialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
pub struct TunerState {
    /// `silent` | `uncertain` | `tracking` | `intune`.
    pub kind: TunerKind,
    /// Измеренная частота (Гц); `None` — оценки нет.
    pub f0: Option<f32>,
    /// Отклонение от цели в центах; `None` — не показываем.
    pub cents: Option<f32>,
    /// Достоверность последнего кадра NSDF.
    pub clarity: f32,
    /// Уровень кадра, dBFS — для индикатора входа (ФТ-16).
    pub db: f32,
    /// Нота цели: струна в режимах «по струнам», ближайшая — в хроматике.
    pub note_midi: Option<u8>,
    /// Целевая частота (Гц) при текущей A4.
    pub target_hz: Option<f32>,
    /// Индексы активных струн; унисон-пара целиком (D-7); в хроматике пусто.
    #[ts(type = "number[]")]
    pub string_indices: Vec<usize>,
}

/// Kind-состояния из 4.4. `Error`/`NoPermission` — состояния аудио-слоя:
/// сам движок их не создаёт, но канал в UI несёт (7.2.1: watchdog
/// сообщает, что захват умер и не восстановился).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, ts_rs::TS)]
#[serde(rename_all = "lowercase")]
pub enum TunerKind {
    Silent,
    Uncertain,
    Tracking,
    InTune,
    /// Микрофон занят или недоступен (4.4).
    Error,
    /// Нет разрешения на микрофон (4.4, TCC).
    NoPermission,
}

/// Чувствительность ввода (6.6, §5.3): порог достоверности `clarity`,
/// при котором показывается цифра. Порог тишины при этом фиксирован (§4.2.1).
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize, ts_rs::TS,
)]
#[serde(rename_all = "lowercase")]
pub enum Sensitivity {
    Low,
    #[default]
    Normal,
    High,
}

impl Sensitivity {
    /// Минимальная достоверность для показа цифры (§5.3): 0,75 / 0,60 / 0,45.
    pub fn clarity_min(self) -> f32 {
        match self {
            Sensitivity::Low => 0.75,
            Sensitivity::Normal => 0.60,
            Sensitivity::High => 0.45,
        }
    }
}

/// Темперация / компенсация строя (1.3):
/// - `Equal` — стандартная равномерная темперация 12-TET;
/// - `Sweetened` — мягкая компенсация для ладовых инструментов;
/// - `JustFifths` — чистые квинты (±2 цента на квинту для смычковых/мандолины).
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Default, serde::Deserialize, serde::Serialize, ts_rs::TS,
)]
#[serde(rename_all = "snake_case")]
pub enum Temperament {
    #[default]
    Equal,
    Sweetened,
    JustFifths,
}

/// Целевая нота и частота струны после каподастра и темперации (P1-2: единый источник истины).
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
pub struct StringTarget {
    pub midi: u8,
    pub hz: f64,
}

fn temperament_offset_cents(t: Temperament, strings: &[u8], index: usize) -> f64 {
    match t {
        Temperament::Equal => 0.0,
        Temperament::Sweetened => {
            // Классическая мягкая компенсация: чуть ниже терция/вторая-третья струны
            // и басы, чтобы аккорды по всему грифу звучали чище. Унисонные пары
            // (напр. 3-струнная балалайка) не расстраиваем относительно друг друга.
            if strings.len() == 6 {
                [-2.0, -1.0, 0.0, -2.5, -1.0, 0.0][index]
            } else if strings.len() == 7 {
                [-2.0, -2.0, -1.0, 0.0, -2.5, -1.0, 0.0][index]
            } else if strings.len() >= 4 && strings.get(strings.len() - 3) == strings.get(index) {
                -2.0
            } else {
                0.0
            }
        }
        Temperament::JustFifths => {
            // Чистые квинты применяются только к строям из трёх квинт (7 полутонов):
            // скрипка/альт/виолончель/мандолина/4-стр. домра/тенор-банджо.
            // Квартовый бас и укулеле остаются в 12-TET.
            let is_fifths =
                strings.len() == 4 && strings.windows(2).all(|w| w[1].saturating_sub(w[0]) == 7);
            if is_fifths {
                [-3.9, -2.0, 0.0, 2.0][index]
            } else {
                0.0
            }
        }
    }
}

fn transpose_midi(midi: u8, capo: i8) -> u8 {
    (i16::from(midi) + i16::from(capo.clamp(-6, 12))).clamp(21, 108) as u8
}

fn target_hz_for(
    strings: &[u8],
    index: usize,
    capo: i8,
    temperament: Temperament,
    a4: f64,
) -> Option<(u8, f64)> {
    let &midi = strings.get(index)?;
    let eff = transpose_midi(midi, capo);
    let base = note::hz(eff, a4);
    let off = temperament_offset_cents(temperament, strings, index);
    Some((eff, base * 2f64.powf(off / 1200.0)))
}

/// Целевые ноты и частоты всех струн строя с учётом каподастра, темперации и A4 (P1-2).
pub fn string_targets(
    tuning: &Tuning,
    a4: f64,
    capo: i8,
    temperament: Temperament,
) -> Vec<StringTarget> {
    (0..tuning.strings.len())
        .filter_map(|i| {
            target_hz_for(&tuning.strings, i, capo, temperament, a4)
                .map(|(midi, hz)| StringTarget { midi, hz })
        })
        .collect()
}

/// Частота MIDI-ноты при заданной A4 (P1-2).
pub fn note_hz(midi: u8, a4: f64) -> f64 {
    note::hz(midi, a4)
}

/// Длительность удержания последнего показания при затухании струны по умолчанию (мс, #13).
pub const DEFAULT_HOLD_MS: u32 = 2500;

/// Конфигурация движка. `tuning = None` — хроматический режим (D-6);
/// `manual_string = Some(i)` — струна, выбранная тапом (ФТ-15).
#[derive(Clone, Debug)]
pub struct EngineConfig {
    pub tuning: Option<Tuning>,
    /// Опорная частота A4, Гц (400–480).
    pub a4: f64,
    /// Допуск «в строе» в центах (2/3/5).
    pub tolerance_cents: f32,
    /// Порог входного RMS-гейта, dBFS (−55 / −45 / −35; дефолт −45).
    pub gate_db: f32,
    pub sensitivity: Sensitivity,
    /// Индекс выбранной струны; `None` — автоопределение.
    pub manual_string: Option<usize>,
    /// Каподастр / транспозиция в полутонах (−6…+12; 0 — без сдвига).
    pub capo: i8,
    /// Темперация / компенсация строя.
    pub temperament: Temperament,
    /// «Низкий диапазон» (5.3): окно 16384 в хроматическом режиме (4.2.3).
    pub low_range: bool,
    /// Удержание показания при затухании струны в мс (#13, дефолт 2500).
    pub hold_ms: u32,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            tuning: None,
            a4: 440.0,
            tolerance_cents: 3.0,
            gate_db: GATE_DB,
            sensitivity: Sensitivity::Normal,
            manual_string: None,
            capo: 0,
            temperament: Temperament::Equal,
            low_range: false,
            hold_ms: DEFAULT_HOLD_MS,
        }
    }
}

const MAX_STACK_INDICES: usize = 8;

/// Стековый буфер индексов струн без аллокаций в горячем пути (P1-5).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StackIndices {
    buf: [usize; MAX_STACK_INDICES],
    len: usize,
}

impl StackIndices {
    pub fn clear(&mut self) {
        self.len = 0;
    }

    pub fn push(&mut self, idx: usize) {
        if self.len < MAX_STACK_INDICES {
            self.buf[self.len] = idx;
            self.len += 1;
        }
    }

    pub fn as_slice(&self) -> &[usize] {
        &self.buf[..self.len]
    }
}

impl std::ops::Deref for StackIndices {
    type Target = [usize];
    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

impl PartialEq<Vec<usize>> for StackIndices {
    fn eq(&self, other: &Vec<usize>) -> bool {
        self.as_slice() == other.as_slice()
    }
}

/// Результат сопоставления частоты с целью.
#[derive(Clone, Debug, PartialEq)]
pub struct MatchOutcome {
    /// Индексы струн цели; унисон-пара подсвечивается целиком (6.3.6).
    pub string_indices: StackIndices,
    /// Нота цели (MIDI).
    pub note_midi: u8,
    /// Целевая частота при текущей A4 (Гц).
    pub target_hz: f32,
    /// Отклонение `1200·log2(f0/target)`, центы.
    pub cents: f32,
    /// Ручной режим, чужая нота (|cents| > 50): струны не подсвечиваются.
    pub foreign: bool,
}

/// Выбор целевой струны (3.5): авто с гистерезисом, ручной, хроматический.
/// Состояние — только текущая струна автоопределения.
#[derive(Clone, Debug, Default)]
pub struct StringMatcher {
    current: Option<usize>,
}

impl StringMatcher {
    pub fn reset(&mut self) {
        self.current = None;
    }

    /// Цель для частоты `f0` (Гц): хроматика при `tuning = None`,
    /// ручная струна при `manual_string`, иначе авто с гистерезисом.
    pub fn match_f0(&mut self, f0: f64, config: &EngineConfig) -> MatchOutcome {
        match (&config.tuning, config.manual_string) {
            (None, _) => self.chromatic(f0, config.a4),
            (Some(tuning), Some(index)) => self.manual(
                f0,
                tuning,
                config.a4,
                config.capo,
                config.temperament,
                index,
            ),
            (Some(tuning), None) => {
                self.auto(f0, tuning, config.a4, config.capo, config.temperament)
            }
        }
    }

    /// Хроматический режим: ближайшая нота равномерной темперации, без струн.
    fn chromatic(&self, f0: f64, a4: f64) -> MatchOutcome {
        let midi = note::nearest_midi(f0, a4);
        let target = note::hz(midi, a4);
        MatchOutcome {
            string_indices: StackIndices::default(),
            note_midi: midi,
            target_hz: target as f32,
            cents: note::cents(f0, target) as f32,
            foreign: false,
        }
    }

    /// Ручной режим: выбранная струна; чужая нота гасит подсветку пары (4.7).
    fn manual(
        &mut self,
        f0: f64,
        tuning: &Tuning,
        a4: f64,
        capo: i8,
        temperament: Temperament,
        index: usize,
    ) -> MatchOutcome {
        match self.string_outcome(f0, tuning, a4, capo, temperament, index) {
            Some(mut outcome) => {
                if outcome.cents.abs() > FOREIGN_CENTS {
                    outcome.foreign = true;
                    outcome.string_indices.clear();
                }
                self.current = Some(index);
                outcome
            }
            // Индекс вне строя (строй сменился) — ведём себя как авто.
            None => self.auto(f0, tuning, a4, capo, temperament),
        }
    }

    /// Автоопределение: ближайшая струна по |cents| с гистерезисом (4.3.6), без аллокаций.
    fn auto(
        &mut self,
        f0: f64,
        tuning: &Tuning,
        a4: f64,
        capo: i8,
        temperament: Temperament,
    ) -> MatchOutcome {
        if tuning.strings.is_empty() {
            return self.chromatic(f0, a4);
        }
        let mut best = 0usize;
        let mut best_abs = f64::INFINITY;
        let mut best_cents = 0.0f64;
        let mut best_target = 0.0f64;
        let mut best_eff_midi = 0u8;
        for i in 0..tuning.strings.len() {
            if let Some((eff_midi, t)) = target_hz_for(&tuning.strings, i, capo, temperament, a4) {
                let c = note::cents(f0, t);
                let abs = c.abs();
                if abs < best_abs {
                    best_abs = abs;
                    best = i;
                    best_cents = c;
                    best_target = t;
                    best_eff_midi = eff_midi;
                }
            }
        }
        let best_midi = tuning.strings[best];
        let mut outcome = MatchOutcome {
            string_indices: unison_indices(tuning, best_midi),
            note_midi: best_eff_midi,
            target_hz: best_target as f32,
            cents: best_cents as f32,
            foreign: false,
        };
        if let Some(current) = self.current {
            if let Some(cur) = self.string_outcome(f0, tuning, a4, capo, temperament, current) {
                let wins = cur.cents.abs() - outcome.cents.abs();
                let leave = cur.cents.abs() > SWITCH_LEAVE_CENTS;
                if !(wins >= SWITCH_WIN_CENTS || leave) {
                    outcome = cur;
                } else {
                    self.current = Some(best);
                }
            } else {
                self.current = Some(best);
            }
        } else {
            self.current = Some(best);
        }
        outcome
    }

    /// Цель-струна `index` с унисон-парой; `None` для индекса вне строя.
    fn string_outcome(
        &self,
        f0: f64,
        tuning: &Tuning,
        a4: f64,
        capo: i8,
        temperament: Temperament,
        index: usize,
    ) -> Option<MatchOutcome> {
        let &midi = tuning.strings.get(index)?;
        let (eff_midi, target) = target_hz_for(&tuning.strings, index, capo, temperament, a4)?;
        Some(MatchOutcome {
            string_indices: unison_indices(tuning, midi),
            note_midi: eff_midi,
            target_hz: target as f32,
            cents: note::cents(f0, target) as f32,
            foreign: false,
        })
    }
}

fn unison_indices(tuning: &Tuning, midi: u8) -> StackIndices {
    let mut out = StackIndices::default();
    for (i, &m) in tuning.strings.iter().enumerate() {
        if m == midi {
            out.push(i);
        }
    }
    out
}

/// Последнее устойчивое показание: в `Uncertain` нота остаётся приглушённой,
/// игла — в последней позиции (6.3.4).
#[derive(Clone, Debug)]
struct LastReading {
    f0: f32,
    cents: f32,
    note_midi: u8,
    target_hz: f32,
    string_indices: StackIndices,
}

/// Движок тюнера: детектор + сглаживание + матчер + удержание «в строе».
pub struct TunerEngine {
    config: EngineConfig,
    fs: u32,
    detector: PitchDetector,
    smoother: SmoothingFilter,
    matcher: StringMatcher,
    /// Сколько мс подряд |cents| ≤ допуска.
    intune_ms: f32,
    last: Option<LastReading>,
    samples_since_confident: u64,
    prev_db: f32,
    attack_blank_ms: f32,
}

impl TunerEngine {
    pub fn new(config: EngineConfig, fs: u32) -> Self {
        Self {
            detector: PitchDetector::new(detector_config(&config, fs)),
            config,
            fs,
            smoother: SmoothingFilter::new(),
            matcher: StringMatcher::default(),
            intune_ms: 0.0,
            last: None,
            samples_since_confident: 0,
            prev_db: -180.0,
            attack_blank_ms: 0.0,
        }
    }

    pub fn config(&self) -> &EngineConfig {
        &self.config
    }

    /// Окно анализа текущего строя (отсчёты) — им пользуется поток анализа.
    pub fn window(&self) -> usize {
        self.detector.config().window
    }

    /// Смена конфигурации: при смене строя/A4/чувствительности пересобирает
    /// `DetectorConfig` (окно из реестра, f_min из фактической цели);
    /// сглаживание и матчер сбрасываются только при смене строя — смена A4
    /// не требует пересчёта истории (4.3.5).
    pub fn set_config(&mut self, config: EngineConfig) {
        let tuning_changed = self.config.tuning != config.tuning;
        let manual_changed = self.config.manual_string != config.manual_string;
        let capo_changed = self.config.capo != config.capo;
        let temperament_changed = self.config.temperament != config.temperament;
        let detector_changed = detector_config(&config, self.fs) != *self.detector.config();
        self.config = config;
        if tuning_changed {
            self.smoother.reset();
            self.matcher.reset();
            self.last = None;
        }
        if tuning_changed || manual_changed || capo_changed {
            self.samples_since_confident = 0;
            self.attack_blank_ms = 0.0;
        }
        if tuning_changed || manual_changed || capo_changed || temperament_changed {
            // Новая цель: удержание «в строе» начинается заново.
            self.intune_ms = 0.0;
        }
        if detector_changed {
            self.detector
                .set_config(detector_config(&self.config, self.fs));
        }
    }

    /// Полный сброс адаптивного состояния (смена устройства, перезапуск).
    pub fn reset(&mut self) {
        self.smoother.reset();
        self.matcher.reset();
        self.intune_ms = 0.0;
        self.last = None;
        self.samples_since_confident = 0;
        self.prev_db = -180.0;
        self.attack_blank_ms = 0.0;
    }

    /// Обрабатывает кадр длиной ≥ [`Self::window`]; возвращает состояние для UI.
    ///
    /// `Estimate::Silent`/`None` → `silent`; `Uncertain` → `uncertain`
    /// (последнее показание остаётся приглушённым); `Pitch` → `tracking`/`intune`.
    pub fn process_frame(&mut self, raw: &mut [f32], fs: u32) -> TunerState {
        let mut out = TunerState {
            kind: TunerKind::Silent,
            f0: None,
            cents: None,
            clarity: 0.0,
            db: -180.0,
            note_midi: None,
            target_hz: None,
            string_indices: Vec::new(),
        };
        self.process_frame_into(raw, fs, HOP, &mut out);
        out
    }

    /// Обрабатывает кадр в предварительно выделенный `TunerState` (0 аллокаций при достаточной
    /// ёмкости `out.string_indices`, P1-5). `hop` задаёт шаг анализа (отсчёты).
    pub fn process_frame_into(
        &mut self,
        raw: &mut [f32],
        fs: u32,
        hop: usize,
        out: &mut TunerState,
    ) {
        if fs != self.fs {
            // Смена частоты дискретизации устройства: параметры от фактической fs (4.7).
            self.fs = fs;
            self.detector.set_config(detector_config(&self.config, fs));
            self.reset();
        }
        let dt_ms = hop as f64 * 1000.0 / f64::from(fs);
        let window = self.detector.config().window;
        let estimate = self.detector.process_frame(raw, fs);
        // Уровень нужен и без оценки — индикатор входа живёт в «Слушаю…» (ФТ-16).
        let db = match estimate {
            Some(Estimate::Pitch { db, .. }) => db,
            _ if raw.len() >= window => level_db(&raw[..window]),
            _ => -180.0,
        };

        // Подавление атаки: при резком скачке громкости (+6 дБ) на активно звучащей струне
        // пропускаем первые 65 мс транзиента, чтобы игла не подпрыгивала при каждом щипке.
        // После паузы (samples_since_confident > 0) это новый щипок — старое показание не морозим.
        if db - self.prev_db >= 6.0
            && self.prev_db > -60.0
            && self.last.is_some()
            && self.samples_since_confident == 0
        {
            self.attack_blank_ms = 65.0;
        }
        self.prev_db = db;

        if self.attack_blank_ms > 0.0
            && self.samples_since_confident == 0
            && matches!(
                estimate,
                Some(Estimate::Pitch { .. }) | Some(Estimate::Uncertain { .. })
            )
        {
            if let Some(last) = self.last.as_ref() {
                self.attack_blank_ms = (self.attack_blank_ms - dt_ms as f32).max(0.0);
                out.kind = if self.intune_ms >= INTUNE_HOLD_MS {
                    TunerKind::InTune
                } else {
                    TunerKind::Tracking
                };
                out.f0 = Some(last.f0);
                out.cents = Some(last.cents);
                out.clarity = 1.0;
                out.db = db;
                out.note_midi = Some(last.note_midi);
                out.target_hz = Some(last.target_hz);
                out.string_indices.clear();
                out.string_indices
                    .extend_from_slice(last.string_indices.as_slice());
                return;
            }
        }

        match estimate {
            None | Some(Estimate::Silent) | Some(Estimate::Uncertain { .. }) => {
                let _ = self.smoother.push(None, dt_ms);
                self.intune_ms = 0.0;
                self.attack_blank_ms = 0.0;
                // Счётчик растёт на hop новых сэмплов за кадр (rev 6.2).
                self.samples_since_confident =
                    self.samples_since_confident.saturating_add(hop as u64);

                let max_samples = (u64::from(self.config.hold_ms) * u64::from(fs)) / 1000;
                let clarity = match estimate {
                    Some(Estimate::Uncertain { clarity }) => clarity,
                    _ => 0.0,
                };

                if let Some(last) = self.last.as_ref() {
                    if self.samples_since_confident <= max_samples {
                        // Удержание последнего показания в состоянии Uncertain (приглушено в UI, #13)
                        out.kind = TunerKind::Uncertain;
                        out.f0 = Some(last.f0);
                        out.cents = Some(last.cents);
                        out.clarity = clarity;
                        out.db = db;
                        out.note_midi = Some(last.note_midi);
                        out.target_hz = Some(last.target_hz);
                        out.string_indices.clear();
                        out.string_indices
                            .extend_from_slice(last.string_indices.as_slice());
                    } else {
                        // Окно удержания истекло: тишина и очистка последнего показания
                        self.last = None;
                        out.kind = TunerKind::Silent;
                        out.f0 = None;
                        out.cents = None;
                        out.clarity = 0.0;
                        out.db = db;
                        out.note_midi = None;
                        out.target_hz = None;
                        out.string_indices.clear();
                    }
                } else if matches!(estimate, Some(Estimate::Uncertain { .. })) {
                    // Неуверенная оценка без предшествующего показания
                    out.kind = TunerKind::Uncertain;
                    out.f0 = None;
                    out.cents = None;
                    out.clarity = clarity;
                    out.db = db;
                    out.note_midi = None;
                    out.target_hz = None;
                    out.string_indices.clear();
                } else {
                    // Тишина без предшествующего показания
                    out.kind = TunerKind::Silent;
                    out.f0 = None;
                    out.cents = None;
                    out.clarity = 0.0;
                    out.db = db;
                    out.note_midi = None;
                    out.target_hz = None;
                    out.string_indices.clear();
                }
            }
            Some(Estimate::Pitch { f0, clarity, .. }) => {
                let Some(f) = self.smoother.push(Some(f64::from(f0)), dt_ms) else {
                    // Недостижимо для f0 > 0; защищаемся без паники в аудио-пути.
                    out.kind = TunerKind::Uncertain;
                    out.f0 = None;
                    out.cents = None;
                    out.clarity = clarity;
                    out.db = db;
                    out.note_midi = None;
                    out.target_hz = None;
                    out.string_indices.clear();
                    return;
                };
                let outcome = self.matcher.match_f0(f, &self.config);

                if outcome.foreign {
                    // Ручной режим, чужая нота: пара не подсвечивается (4.7).
                    self.intune_ms = 0.0;
                    self.samples_since_confident =
                        self.samples_since_confident.saturating_add(hop as u64);
                    let max_samples = (u64::from(self.config.hold_ms) * u64::from(fs)) / 1000;
                    let last = if self.samples_since_confident <= max_samples {
                        self.last.as_ref()
                    } else {
                        self.last = None;
                        None
                    };
                    out.kind = TunerKind::Uncertain;
                    out.f0 = last.map(|l| l.f0);
                    out.cents = last.map(|l| l.cents);
                    out.clarity = clarity;
                    out.db = db;
                    out.note_midi = last.map(|l| l.note_midi);
                    out.target_hz = last.map(|l| l.target_hz);
                    out.string_indices.clear();
                    return;
                }

                self.samples_since_confident = 0;

                // Смена цели (струны/ноты) перезапускает удержание «в строе».
                let target_changed = self.last.as_ref().is_none_or(|l| {
                    l.note_midi != outcome.note_midi || l.string_indices != outcome.string_indices
                });
                if target_changed {
                    self.intune_ms = 0.0;
                }
                let exit_tol = self.config.tolerance_cents * 1.4;
                let was_intune = self.intune_ms >= INTUNE_HOLD_MS;
                if outcome.cents.abs() <= self.config.tolerance_cents {
                    self.intune_ms += dt_ms as f32;
                } else if was_intune && outcome.cents.abs() <= exit_tol {
                    // Гистерезис выхода из «в строе»: мелкие колебания не срывают статус.
                } else {
                    self.intune_ms = 0.0;
                }
                out.kind = if self.intune_ms >= INTUNE_HOLD_MS {
                    TunerKind::InTune
                } else {
                    TunerKind::Tracking
                };
                out.f0 = Some(f as f32);
                out.cents = Some(outcome.cents);
                out.clarity = clarity;
                out.db = db;
                out.note_midi = Some(outcome.note_midi);
                out.target_hz = Some(outcome.target_hz);
                out.string_indices.clear();
                out.string_indices
                    .extend_from_slice(outcome.string_indices.as_slice());

                self.last = Some(LastReading {
                    f0: f as f32,
                    cents: outcome.cents,
                    note_midi: outcome.note_midi,
                    target_hz: outcome.target_hz,
                    string_indices: outcome.string_indices,
                });
            }
        }
    }
}

/// Конфигурация детектора из конфига движка: окно по строю (реестр),
/// `f_min` — фактическая нижняя цель при текущей A4. Порог тишины —
/// фиксированный §4.2.1; чувствительность двигает `clarity_min` (§5.3).
fn detector_config(config: &EngineConfig, fs: u32) -> DetectorConfig {
    let mut cfg = match &config.tuning {
        Some(tuning) => {
            if config.capo == 0 {
                DetectorConfig::for_tuning(tuning, config.a4, fs)
            } else {
                let mut shifted = tuning.clone();
                for m in &mut shifted.strings {
                    *m = transpose_midi(*m, config.capo);
                }
                DetectorConfig::for_tuning(&shifted, config.a4, fs)
            }
        }
        // Хроматика: 4096, с «Низким диапазоном» — 16384 (4.2.3, D-3).
        None => DetectorConfig::for_chromatic(config.low_range, fs),
    };
    cfg.gate_db = config.gate_db.clamp(-65.0, -25.0);
    cfg.clarity_min = config.sensitivity.clarity_min();
    cfg
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::music::registry::InstrumentRegistry;
    use crate::music::tunings::LocalizedName;

    const FS: u32 = 48_000;

    fn config(tuning: Option<Tuning>, a4: f64) -> EngineConfig {
        EngineConfig {
            tuning,
            a4,
            tolerance_cents: 3.0,
            gate_db: GATE_DB,
            sensitivity: Sensitivity::Normal,
            manual_string: None,
            capo: 0,
            temperament: Temperament::Equal,
            low_range: false,
            hold_ms: DEFAULT_HOLD_MS,
        }
    }

    fn engine(tuning: Option<Tuning>, a4: f64) -> TunerEngine {
        TunerEngine::new(config(tuning, a4), FS)
    }

    fn guitar() -> Tuning {
        InstrumentRegistry::new()
            .tuning("guitar", "standard_e")
            .unwrap()
            .clone()
    }

    fn balalaika() -> Tuning {
        InstrumentRegistry::new()
            .tuning("balalaika", "balalaika_prima")
            .unwrap()
            .clone()
    }

    fn sine(freq: f64, amp: f32) -> Vec<f32> {
        (0..4096)
            .map(|i| {
                let t = f64::from(i) / f64::from(FS);
                (f64::from(amp) * (2.0 * std::f64::consts::PI * freq * t).sin()) as f32
            })
            .collect()
    }

    /// Прогон `n` кадров и итоговое состояние (окно гитары 4096).
    fn run_frames(engine: &mut TunerEngine, freq: f64, n: usize) -> TunerState {
        let mut state = None;
        for _ in 0..n {
            let mut frame = sine(freq, 0.1);
            state = Some(engine.process_frame(&mut frame, FS));
        }
        state.expect("хотя бы один кадр")
    }

    #[test]
    fn e2_seven_cents_flat() {
        let target = note::hz(40, 440.0); // E2 = 82,41 Гц
        let f = target * 2f64.powf(-7.0 / 1200.0);
        let mut e = engine(Some(guitar()), 440.0);
        let st = run_frames(&mut e, f, 1);
        assert_eq!(st.kind, TunerKind::Tracking);
        let c = st.cents.expect("центы видны");
        assert!((c + 7.0).abs() < 1.0, "cents = {c}");
        assert_eq!(st.note_midi, Some(40));
        assert!((st.target_hz.expect("target") - target as f32).abs() < 0.01);
        assert_eq!(st.string_indices, vec![0]);
    }

    #[test]
    fn intune_after_250ms_and_reset_on_exit() {
        let f = note::hz(40, 440.0);
        let mut e = engine(Some(guitar()), 440.0);
        // 11 кадров = 234,7 мс < 250 мс — ещё не «в строе».
        for i in 0..11 {
            let st = run_frames(&mut e, f, 1);
            assert_eq!(st.kind, TunerKind::Tracking, "кадр {i}");
        }
        // 12-й кадр: 256 мс ≥ 250 мс.
        let st = run_frames(&mut e, f, 1);
        assert_eq!(st.kind, TunerKind::InTune);

        // Выход за допуск: +15 центов > 3 — сразу в Tracking (4.4), без задержки.
        let f15 = f * 2f64.powf(15.0 / 1200.0);
        for i in 0..25 {
            let st = run_frames(&mut e, f15, 1);
            if i > 1 {
                assert_eq!(st.kind, TunerKind::Tracking, "кадр {i} после выхода");
            }
        }
        // Возврат в допуск: EMA возвращается к нулю, затем 250 мс удержания —
        // снова «в строе».
        let mut intune_at = None;
        for i in 0..25 {
            if run_frames(&mut e, f, 1).kind == TunerKind::InTune {
                intune_at = Some(i);
                break;
            }
        }
        assert!(
            intune_at.is_some(),
            "после возврата в допуск — снова «в строе»"
        );
        // Синус 0,1: −23 dBFS минус переход ФВЧ в начале кадра → ≈ −24,5.
        assert!(st.db > -30.0 && st.db < -20.0, "db = {}", st.db);
    }

    #[test]
    fn silence_is_listening() {
        let mut e = engine(Some(guitar()), 440.0);
        // Без предшествующего сигнала — сразу Silent.
        let mut frame = vec![0f32; 4096];
        let st = e.process_frame(&mut frame, FS);
        assert_eq!(st.kind, TunerKind::Silent);
        assert_eq!(st.f0, None);
        assert_eq!(st.cents, None);
        assert_eq!(st.note_midi, None);
        assert_eq!(st.string_indices, Vec::<usize>::new());

        // После ноты — удержание в Uncertain в пределах hold_ms (2500 мс).
        run_frames(&mut e, note::hz(40, 440.0), 3);
        let st = e.process_frame(&mut frame, FS);
        assert_eq!(st.kind, TunerKind::Uncertain);
        assert_eq!(st.note_midi, Some(40));
        assert!(st.cents.is_some());

        // По истечении 2500 мс (2500 * 48000 / 1000 = 120 000 сэмплов;
        // HOP = 1024 сэмплов на вызов -> 118 кадров) показание сбрасывается в Silent.
        // До 117 кадров удержание продолжается:
        for _ in 0..109 {
            let s = e.process_frame(&mut frame, FS);
            assert_eq!(s.kind, TunerKind::Uncertain);
            assert_eq!(s.note_midi, Some(40));
        }
        // Ещё 15 кадров (суммарно 1 + 109 + 15 = 125 кадров > 117.1875):
        for _ in 0..15 {
            e.process_frame(&mut frame, FS);
        }
        let st = e.process_frame(&mut frame, FS);
        assert_eq!(st.kind, TunerKind::Silent);
        assert_eq!(st.f0, None);
        assert_eq!(st.cents, None);
        assert_eq!(st.note_midi, None);
        assert_eq!(st.string_indices, Vec::<usize>::new());
    }

    #[test]
    fn decay_hold_and_immediate_recovery_on_new_signal() {
        let mut e = engine(Some(guitar()), 440.0);
        // Звучит E2 (MIDI 40)
        run_frames(&mut e, note::hz(40, 440.0), 3);

        // Тишина — попадаем в окно удержания
        let mut silent_frame = vec![0f32; 4096];
        let st = e.process_frame(&mut silent_frame, FS);
        assert_eq!(st.kind, TunerKind::Uncertain);
        assert_eq!(st.note_midi, Some(40));

        // Новый сигнал во время удержания: сразу Tracking без задержки (#13)
        let st_new = run_frames(&mut e, note::hz(40, 440.0), 1);
        assert_eq!(st_new.kind, TunerKind::Tracking);
        assert_eq!(st_new.note_midi, Some(40));

        // Смена ноты на A2 (MIDI 45) устойчиво считывается после заполнения фильтра
        let st_a2 = run_frames(&mut e, note::hz(45, 440.0), 15);
        assert_eq!(st_a2.kind, TunerKind::Tracking);
        assert_eq!(st_a2.note_midi, Some(45));
    }

    #[test]
    fn reset_and_config_clears_hold() {
        let mut e = engine(Some(guitar()), 440.0);
        run_frames(&mut e, note::hz(40, 440.0), 3);

        // Сброс движка очищает последнее показание и счётчик сэмплов
        e.reset();
        let mut silent_frame = vec![0f32; 4096];
        let st = e.process_frame(&mut silent_frame, FS);
        assert_eq!(st.kind, TunerKind::Silent);
        assert_eq!(st.note_midi, None);
    }

    #[test]
    fn short_frame_is_uncertain() {
        let mut e = engine(Some(guitar()), 440.0);
        let mut frame = vec![0f32; 100];
        let st = e.process_frame(&mut frame, FS);
        assert_eq!(st.kind, TunerKind::Uncertain);
        assert_eq!(st.f0, None);
    }

    /// Тесный строй E2–F2 (100 центов): переключение только при выигрыше ≥ 10.
    fn two_string_tuning() -> Tuning {
        Tuning {
            id: "two".into(),
            instrument_id: "guitar".into(),
            name: LocalizedName::Custom("two".into()),
            strings: vec![40, 41],
            built_in: false,
        }
    }

    #[test]
    fn string_switch_hysteresis() {
        let e2 = note::hz(40, 440.0);
        let mut e = engine(Some(two_string_tuning()), 440.0);

        // Устойчиво на струне 0.
        let st = run_frames(&mut e, e2, 25);
        assert_eq!(st.string_indices, vec![0]);

        // E2+54: струна 1 ближе на 8 центов (< 10) — остаёмся на 0 (4.3.6).
        let st = run_frames(&mut e, e2 * 2f64.powf(54.0 / 1200.0), 25);
        assert_eq!(
            st.string_indices,
            vec![0],
            "выигрыш < 10 — не переключаемся"
        );
        assert!(
            (st.cents.unwrap() - 54.0).abs() < 2.0,
            "cents = {}",
            st.cents.unwrap()
        );

        // E2+56: струна 1 выигрывает 12 центов — переключение.
        let st = run_frames(&mut e, e2 * 2f64.powf(56.0 / 1200.0), 25);
        assert_eq!(st.string_indices, vec![1], "выигрыш ≥ 10 — переключаемся");
        assert!((st.cents.unwrap() + 44.0).abs() < 2.0);

        // E2+95: текущая далеко за ±60 — берём ближайшую (строка 1, −5 центов).
        let st = run_frames(&mut e, e2 * 2f64.powf(95.0 / 1200.0), 25);
        assert_eq!(st.string_indices, vec![1]);
        assert!(st.cents.unwrap().abs() < 10.0);
    }

    #[test]
    fn balalaika_unison_pair_in_auto() {
        let e4 = note::hz(64, 440.0);
        let mut e = engine(Some(balalaika()), 440.0);
        let st = run_frames(&mut e, e4, 1);
        assert_eq!(st.note_midi, Some(64));
        assert_eq!(
            st.string_indices,
            vec![0, 1],
            "пара E4+E4 подсвечивается целиком"
        );
        assert!((st.target_hz.unwrap() - e4 as f32).abs() < 0.05);
        // A4 — третья струна, пара не подтягивается.
        let st = run_frames(&mut e, note::hz(69, 440.0), 25);
        assert_eq!(st.string_indices, vec![2]);
    }

    #[test]
    fn chromatic_nearest_note_without_strings() {
        let mut e = engine(None, 440.0);
        let st = run_frames(&mut e, 443.0, 1);
        assert_eq!(st.kind, TunerKind::Tracking);
        assert_eq!(st.note_midi, Some(69));
        assert_eq!(st.string_indices, Vec::<usize>::new());
        let c = st.cents.unwrap();
        let expected = 1200.0f64 * (443.0f64 / 440.0).log2();
        assert!((f64::from(c) - expected).abs() < 1.0, "cents = {c}");
        assert!((st.target_hz.unwrap() - 440.0).abs() < 0.01);

        let st = run_frames(&mut e, 466.16, 25); // A#4
        assert_eq!(st.note_midi, Some(70));
        assert!(st.cents.unwrap().abs() < 1.0);
    }

    #[test]
    fn a4_442_recomputes_targets() {
        let a2_442 = note::hz(45, 442.0); // ровно 110,5 Гц
        let mut e = engine(Some(guitar()), 442.0);
        let st = run_frames(&mut e, a2_442, 1);
        assert_eq!(st.string_indices, vec![1]);
        assert!((st.target_hz.unwrap() - 110.5).abs() < 0.01);
        assert!(st.cents.unwrap().abs() < 1.0);

        // Смена A4 на 440: цель 110,0 — сглаженная история не сбрасывается (4.3.5),
        // центы съезжают на +7,85, струна остаётся выбранной.
        e.set_config(config(Some(guitar()), 440.0));
        let st = run_frames(&mut e, a2_442, 25);
        assert_eq!(st.string_indices, vec![1]);
        assert!((st.target_hz.unwrap() - 110.0).abs() < 0.01);
        let expected = 1200.0f64 * (110.5f64 / 110.0).log2();
        assert!(
            (f64::from(st.cents.unwrap()) - expected).abs() < 1.0,
            "cents = {}",
            st.cents.unwrap()
        );
    }

    #[test]
    fn tuning_change_resets_smoothing() {
        let mut e = engine(Some(guitar()), 440.0);
        run_frames(&mut e, note::hz(40, 440.0), 25);
        // Новый строй: фильтр сброшен — первый кадр проходит без «приползания».
        e.set_config(config(Some(balalaika()), 440.0));
        let st = run_frames(&mut e, note::hz(64, 440.0), 1);
        assert_eq!(st.note_midi, Some(64));
        assert!(st.cents.unwrap().abs() < 1.0, "после сброса сглаживания");
    }

    #[test]
    fn manual_string_and_foreign_note() {
        let mut matcher = StringMatcher::default();
        let cfg = EngineConfig {
            tuning: Some(guitar()),
            a4: 440.0,
            tolerance_cents: 3.0,
            gate_db: GATE_DB,
            sensitivity: Sensitivity::Normal,
            manual_string: Some(1),
            capo: 0,
            temperament: Temperament::Equal,
            low_range: false,
            hold_ms: DEFAULT_HOLD_MS,
        };
        // A2 точно — выбранная струна.
        let o = matcher.match_f0(note::hz(45, 440.0), &cfg);
        assert_eq!(o.string_indices, vec![1]);
        assert_eq!(o.note_midi, 45);
        assert!(o.cents.abs() < 1e-6);
        assert!(!o.foreign);

        // E2 для выбранной A2 — чужая нота: пара пустая (4.7).
        let o = matcher.match_f0(note::hz(40, 440.0), &cfg);
        assert!(o.foreign);
        assert!(o.string_indices.is_empty());

        // Ручной выбор унисон-пары: любая из E4 даёт пару (6.3.6).
        let cfg_b = EngineConfig {
            tuning: Some(balalaika()),
            a4: 440.0,
            tolerance_cents: 3.0,
            gate_db: GATE_DB,
            sensitivity: Sensitivity::Normal,
            manual_string: Some(1),
            capo: 0,
            temperament: Temperament::Equal,
            low_range: false,
            hold_ms: DEFAULT_HOLD_MS,
        };
        let o = matcher.match_f0(note::hz(64, 440.0), &cfg_b);
        assert_eq!(o.string_indices, vec![0, 1]);
        assert!(!o.foreign);

        // Индекс вне строя — автоопределение, не паника.
        let cfg_bad = EngineConfig {
            manual_string: Some(9),
            ..cfg_b.clone()
        };
        let o = matcher.match_f0(note::hz(69, 440.0), &cfg_bad);
        assert_eq!(o.string_indices, vec![2]);
        assert!(!o.foreign);
    }

    #[test]
    fn manual_string_in_engine_is_uncertain_on_foreign() {
        let cfg = EngineConfig {
            tuning: Some(guitar()),
            a4: 440.0,
            tolerance_cents: 3.0,
            gate_db: GATE_DB,
            sensitivity: Sensitivity::Normal,
            manual_string: Some(0), // E2
            capo: 0,
            temperament: Temperament::Equal,
            low_range: false,
            hold_ms: DEFAULT_HOLD_MS,
        };
        let mut e = TunerEngine::new(cfg, FS);
        // Сначала точно E2 — tracking на выбранной струне.
        let st = run_frames(&mut e, note::hz(40, 440.0), 1);
        assert_eq!(st.kind, TunerKind::Tracking);
        assert_eq!(st.string_indices, vec![0]);
        // Потом чужая A2: kind = uncertain, пара не подсвечивается.
        let st = run_frames(&mut e, note::hz(45, 440.0), 1);
        assert_eq!(st.kind, TunerKind::Uncertain);
        assert!(st.string_indices.is_empty());
        // Последнее показание остаётся (игла на месте, нота приглушена).
        assert_eq!(st.note_midi, Some(40));
        assert!(st.cents.is_some());
    }

    #[test]
    fn sensitivity_shifts_clarity() {
        assert_eq!(Sensitivity::Low.clarity_min(), 0.75);
        assert_eq!(Sensitivity::Normal.clarity_min(), 0.60);
        assert_eq!(Sensitivity::High.clarity_min(), 0.45);
        // Порог тишины фиксирован §4.2.1 и от чувствительности не зависит.
        for sens in [Sensitivity::Low, Sensitivity::Normal, Sensitivity::High] {
            let cfg = detector_config(
                &EngineConfig {
                    sensitivity: sens,
                    ..config(Some(guitar()), 440.0)
                },
                FS,
            );
            assert_eq!(cfg.clarity_min, sens.clarity_min());
            assert_eq!(cfg.gate_db, GATE_DB);
        }
    }

    /// Детерминированный шум (LCG, как в тестах dsp/pitch.rs).
    fn lcg(state: &mut u32) -> f32 {
        *state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (*state as f32 / u32::MAX as f32 - 0.5) * 2.0
    }

    /// Синус + шум: достоверность NSDF регулируется амплитудой шума.
    fn noisy_frame(freq: f64, sine_amp: f32, noise_amp: f32) -> Vec<f32> {
        let mut state = 0x5EED_u32;
        (0..4096)
            .map(|i| {
                let t = i as f64 / f64::from(FS);
                sine_amp * (2.0 * std::f64::consts::PI * freq * t).sin() as f32
                    + noise_amp * lcg(&mut state)
            })
            .collect()
    }

    /// Прямое измерение clarity кадра детектором с clarity_min = 0:
    /// обе ветви Estimate несут фактическую достоверность.
    fn measure_clarity(frame: &mut [f32]) -> f32 {
        let mut cfg = DetectorConfig::new(4096, FS, 82.41);
        cfg.clarity_min = 0.0;
        let mut probe = PitchDetector::new(cfg);
        match probe.process_frame(frame, FS) {
            Some(Estimate::Pitch { clarity, .. }) | Some(Estimate::Uncertain { clarity }) => {
                clarity
            }
            _ => 0.0,
        }
    }

    #[test]
    fn mid_clarity_frame_tracks_on_high_and_uncertain_on_normal() {
        // Ищем детерминированный шум с clarity в середине (0.45, 0.60):
        // синтетика вместо живого «играйте чище» (0.3).
        let f = note::hz(40, 440.0);
        let mut chosen = None;
        for step in 0..60 {
            let noise_amp = 0.08 + step as f32 * 0.01;
            let clarity = measure_clarity(&mut noisy_frame(f, 0.12, noise_amp));
            if (0.48..0.57).contains(&clarity) {
                chosen = Some((noise_amp, clarity));
                break;
            }
        }
        let Some((noise_amp, clarity)) = chosen else {
            panic!("не нашли амплитуду шума с clarity в (0.45, 0.60)");
        };

        // High: clarity ≥ 0.45 → Pitch → Tracking.
        let mut high = TunerEngine::new(
            EngineConfig {
                sensitivity: Sensitivity::High,
                ..config(Some(guitar()), 440.0)
            },
            FS,
        );
        let mut frame = noisy_frame(f, 0.12, noise_amp);
        let st = high.process_frame(&mut frame, FS);
        assert_eq!(st.kind, TunerKind::Tracking, "clarity = {clarity}");

        // Normal: тот же кадр, clarity < 0.60 → Uncertain.
        let mut normal = engine(Some(guitar()), 440.0);
        let mut frame = noisy_frame(f, 0.12, noise_amp);
        let st = normal.process_frame(&mut frame, FS);
        assert_eq!(st.kind, TunerKind::Uncertain, "clarity = {clarity}");
    }

    #[test]
    fn tuner_state_serializes_camel_case() {
        let st = TunerState {
            kind: TunerKind::InTune,
            f0: Some(82.41),
            cents: Some(0.0),
            clarity: 0.93,
            db: -23.5,
            note_midi: Some(40),
            target_hz: Some(82.41),
            string_indices: vec![0],
        };
        let v = serde_json::to_value(&st).expect("сериализация");
        assert_eq!(v["kind"], "intune");
        assert!((v["f0"].as_f64().unwrap() - 82.41).abs() < 1e-3);
        assert_eq!(v["noteMidi"], 40);
        assert!((v["targetHz"].as_f64().unwrap() - 82.41).abs() < 1e-3);
        assert_eq!(v["stringIndices"], serde_json::json!([0]));
        assert!(v.get("note_midi").is_none(), "camelCase, не snake_case");
        assert!((v["clarity"].as_f64().unwrap() - 0.93).abs() < 1e-3);
        assert_eq!(v["db"], -23.5);
    }

    #[test]
    fn window_follows_tuning() {
        let mut e = engine(Some(guitar()), 440.0);
        assert_eq!(e.window(), 4096);
        let bass5 = InstrumentRegistry::new()
            .tuning("bass", "bass5")
            .unwrap()
            .clone();
        e.set_config(config(Some(bass5), 440.0));
        assert_eq!(e.window(), 16384);
        assert_eq!(engine(None, 440.0).window(), 4096);
    }

    #[test]
    fn low_range_switches_chromatic_window() {
        // «Низкий диапазон» (5.3): окно хроматики 4096 → 16384 (4.2.3, D-3).
        let mut e = engine(None, 440.0);
        assert_eq!(e.window(), 4096);
        e.set_config(EngineConfig {
            low_range: true,
            ..config(None, 440.0)
        });
        assert_eq!(e.window(), 16384);
        // Выключение возвращает базовое окно.
        e.set_config(config(None, 440.0));
        assert_eq!(e.window(), 4096);
    }

    #[test]
    fn capo_shifts_target_midi_and_hz() {
        let mut matcher = StringMatcher::default();
        let cfg = EngineConfig {
            capo: 2,
            manual_string: Some(0), // E2 (40) + 2 = F#2 (42)
            ..config(Some(guitar()), 440.0)
        };
        let o = matcher.match_f0(note::hz(42, 440.0), &cfg);
        assert_eq!(o.note_midi, 42);
        assert_eq!(o.string_indices, vec![0]);
        assert!(o.cents.abs() < 1e-4);
    }

    #[test]
    fn sweetened_temperament_offsets_third_string() {
        let mut matcher = StringMatcher::default();
        let cfg = EngineConfig {
            temperament: Temperament::Sweetened,
            manual_string: Some(3), // 4-я от низа (G3, индекс 3 в 6-струнной гитаре: -2.5 цента)
            ..config(Some(guitar()), 440.0)
        };
        // Если подаём точную 12-TET G3, при смещении -2.5 цента тюнер должен показать +2.5 цента выше.
        let o = matcher.match_f0(note::hz(55, 440.0), &cfg);
        assert!((o.cents - 2.5).abs() < 0.05, "cents = {}", o.cents);
    }

    #[test]
    fn temperament_respects_unisons_and_fifths() {
        let mut matcher = StringMatcher::default();
        // Балалайка-прима (унисон E4+E4) в Sweetened не расстраивает первую E4 относительно второй.
        let cfg_bal = EngineConfig {
            temperament: Temperament::Sweetened,
            manual_string: Some(0),
            ..config(Some(balalaika()), 440.0)
        };
        let o0 = matcher.match_f0(note::hz(64, 440.0), &cfg_bal);
        assert!(o0.cents.abs() < 1e-4, "balalaika E4 cents = {}", o0.cents);

        // JustFifths применяется к скрипке (квинтовый строй), но не к 4-струнному басу (квартовый).
        let reg = InstrumentRegistry::new();
        let violin = reg.tuning("violin", "violin_std").unwrap().clone();
        let bass4 = reg.tuning("bass", "bass4").unwrap().clone();

        let o_v = matcher.match_f0(
            note::hz(55, 440.0),
            &EngineConfig {
                temperament: Temperament::JustFifths,
                manual_string: Some(0),
                ..config(Some(violin), 440.0)
            },
        );
        assert!(
            (o_v.cents - 3.9).abs() < 0.05,
            "violin G3 cents = {}",
            o_v.cents
        );

        let o_b = matcher.match_f0(
            note::hz(28, 440.0),
            &EngineConfig {
                temperament: Temperament::JustFifths,
                manual_string: Some(0),
                ..config(Some(bass4), 440.0)
            },
        );
        assert!(o_b.cents.abs() < 1e-4, "bass4 E1 cents = {}", o_b.cents);
    }

    #[test]
    fn fresh_pluck_after_silence_skips_attack_blanking_of_old_note() {
        let mut e = engine(Some(guitar()), 440.0);
        // Играем E2, затем >400 мс тихого фона (~−52 dBFS > −60 dBFS, но ниже порога гейта),
        // чтобы фильтр сглаживания сбросился, но удержание self.last ещё не истекло.
        run_frames(&mut e, note::hz(40, 440.0), 5);
        let mut st_hold = None;
        for _ in 0..20 {
            let mut bg = sine(440.0, 0.003);
            st_hold = Some(e.process_frame(&mut bg, FS));
        }
        assert_eq!(st_hold.unwrap().kind, TunerKind::Uncertain);

        // Новый громкий щипок A2 не морозит старый E2 на 65 мс, а сразу даёт A2.
        let st_a2 = run_frames(&mut e, note::hz(45, 440.0), 1);
        assert_eq!(st_a2.note_midi, Some(45));
    }

    #[test]
    fn attack_blanking_resets_across_pause_even_when_armed_on_pluck() {
        let mut e = engine(Some(guitar()), 440.0);
        // Тихий E2 (−38 дБ), затем громкий повторный E2 (−17 дБ) — взводит attack_blank_ms.
        run_frames(&mut e, note::hz(40, 440.0), 4);
        let mut loud_e2 = sine(note::hz(40, 440.0), 0.35);
        let _ = e.process_frame(&mut loud_e2, FS);
        // Пауза 500 мс (~24 кадра тишины, < hold_ms 2500 мс, > 400 мс сброса сглаживания)
        for _ in 0..24 {
            let mut silent = vec![0f32; 4096];
            let _ = e.process_frame(&mut silent, FS);
        }
        // Новый щипок A2: attack_blank_ms сброшен на тишине, первый же кадр показывает A2.
        let st = run_frames(&mut e, note::hz(45, 440.0), 1);
        assert_eq!(st.note_midi, Some(45));
    }
}
