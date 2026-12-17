# Handoff: ZeroCent (`v1.0.0`)

Мультиинструментальный офлайн-тюнер на **Rust + Tauri 2 + Svelte 5 + TypeScript** для macOS, Windows, Linux и Android. Репозиторий: <https://github.com/eop10/zerocent>.

## Состояние и архитектура

- **12 инструментов / 26 встроенных строёв** в `crates/tuner-core/src/music/` (`guitar`, `bass`, `ukulele`, `violin`, `viola`, `cello`, `contrabass`, `banjo`, `mandolin`, `domra`, `balalaika`, `chromatic`).
- **DSP (`crates/tuner-core`)** (`#![forbid(unsafe_code)]`, 0 аллокаций в `TunerEngine::process_frame_into`):
  - Однополюсный HPF + удаление DC + RMS/dBFS-гейт с гистерезисом.
  - **FFT-NSDF (`realfft` O(N log N))** + выбор первого пика MPM + октавная проверка + параболическая интерполяция.
  - Адаптивное окно (`4096` ≥ E2 / `8192` B1–D#2 / `16384` B0–A#1 или хроматика с `lowRange`), сглаживание (медиана + адаптивная EMA по `log2(f)`), подавление атаки (attack blanking), удержание ноты при затухании (hold 700 мс) и автопереход струн.
  - Поддержка каподастра (`-6..+12`), темпераций (`equal`, `sweetened`, `just_fifths`) и единого расчёта целевых частот (`string_targets`, `note_hz`).
- **Аудио (`crates/tuner-audio`)**: `cpal` (CoreAudio / WASAPI / ALSA) на desktop и `oboe` (AAudio / OpenSL ES) на Android → lock-free `rtrb` SPSC-буфер → поток анализатора → `StateSink` (канал ~60 Гц) под наблюдением `SupervisedCapture` (переоткрытие при зависании/ошибке, счётчик overrun).
- **Хранение (`crates/tuner-storage`)**: `settings.json` (v3) и `presets.json` (v1) с атомарной записью (`tmp` + `rename`), карантином битого JSON, миграциями, лимитом 20 пресетов на инструмент и защитой файлов с более новой `schema_version` от перезаписи.
- **Tauri-оболочка (`src-tauri`)**: тонкий мост `AppState`, асинхронные IPC-команды, атомарная конфигурация `apply_config`, диагностика `get_diagnostics`, ротация логов (до 3 × 512 КБ) в release и debug, проверка TS-контрактов `ts-rs` (`ui/src/lib/bindings.ts`).
- **UI (`ui/`)**: Svelte 5 + Vite + Vitest (`79+` тестов, `svelte-check`), шкала-нониус и стробоскоп, спарклайн стабильности, камертон Web Audio, калибровка A4 по микрофону, проверка мензуры на 12-м ладу, экспорт/импорт пресетов JSON, онбординг-подсказка, RU/EN и light/dark/system темы.

## Полезные команды

```bash
# Проверка версий во всех манифестах
./scripts/bump-version.sh --check

# Rust: форматирование, clippy, тесты (включая no_alloc, pitch_accuracy, ts_bindings)
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# Обновить TS-контракты при изменении Rust DTO
UPDATE_BINDINGS=1 cargo test -p app ts_bindings

# Release-бенчмарк бюджета DSP (4096 ≤ 3 мс, 8192 ≤ 6 мс, 16384 ≤ 14 мс)
cargo test -p tuner-core --release --test perf -- --ignored --nocapture

# Frontend: типы, unit/component-тесты, сборка
npm --prefix ui run check
npm --prefix ui run test
npm --prefix ui run build
```

## Открытые хвосты для будущих итераций

- End-to-end тесты WebView (`tauri-driver` / WebdriverIO) на desktop/Android.
- Локализация `en.lproj` / `ru.lproj` `InfoPlist.strings` и подпись Apple Developer ID / notarization при наличии сертификата.
- Вторичная сборка документации (`make -C docs html`) в CI при наличии Python/Sphinx в образе.
