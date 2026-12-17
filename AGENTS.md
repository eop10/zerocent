# AGENTS.md — ZeroCent

Offline multi-instrument tuner (`tuner-core` + `tuner-audio` + `tuner-storage` + `src-tauri` + Svelte 5 UI).

## Architecture & Invariants
- `crates/tuner-core`: Pure DSP (FFT-NSDF via `realfft`, MPM, adaptive window `4096`/`8192`/`16384`, attack blanking, hold state) and music catalog (`12` instruments: 11 stringed + `chromatic`, `26` built-in tunings). **`#![forbid(unsafe_code)]` — zero `unsafe`, zero I/O, zero allocations in `TunerEngine::process_frame_into` (verified by `no_alloc.rs`).**
- `crates/tuner-audio`: Real-time capture (`cpal` on macOS/Windows/Linux, `oboe` on Android) pushing PCM into lock-free `rtrb` ring buffer -> analyzer thread -> throttled `StateSink` (`SupervisedCapture` watchdog). No allocations/mutexes inside the audio callback.
- `crates/tuner-storage`: Schema-versioned JSON storage (`settings.json` v3, `presets.json` v1) with atomic temp+rename writes, corruption quarantine, and read-only guard against newer schemas.
- `src-tauri`: Thin Tauri v2 shell (`AppState`, async IPC commands, `ts-rs` contract verification in `ui/src/lib/bindings.ts`, log rotation in release & debug).
- `ui`: Svelte 5 + TypeScript + Vite (`npm --prefix ui run check|test|build`). Contract types live in `ui/src/lib/bindings.ts` and music math authority lives in Rust (`get_string_targets`, `get_note_hz`, `apply_config`).

## Standard Verification Commands
- Format, lint, and full Rust test suite (including `ts_bindings` and `no_alloc`):
  ```bash
  cargo fmt --all -- --check
  cargo clippy --workspace --all-targets -- -D warnings
  cargo test --workspace
  ```
- Regenerate TS bindings after Rust DTO changes:
  ```bash
  UPDATE_BINDINGS=1 cargo test -p app ts_bindings
  ```
- Release DSP performance budget test (4096 ≤ 3 ms, 8192 ≤ 6 ms, 16384 ≤ 14 ms):
  ```bash
  cargo test -p tuner-core --release --test perf -- --ignored --nocapture
  ```
- UI type-check, tests, and build:
  ```bash
  npm --prefix ui run check
  npm --prefix ui run test
  npm --prefix ui run build
  ```
- Manifest version parity check / bump:
  ```bash
  ./scripts/bump-version.sh --check
  ./scripts/bump-version.sh X.Y.Z
  ```
