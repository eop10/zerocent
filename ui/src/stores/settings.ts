//! Настройки и выбор инструмент → строй → струны (D-5, D-7, 6.3.5).
//! Переживают перезапуск (5.2–5.3): `loadSettings` наполняет стор из файла,
//! каждое изменение уходит в движок сразу, а в файл — debounce 300 мс.
//! UI-настройки (тема, язык) тоже сохраняются: файл — источник правды.

import { derived, get, writable } from 'svelte/store';
import { clampReference } from '../lib/format';
import type { ConfigDto, Instrument, Sensitivity, Settings, Temperament, Tuning } from '../lib/types';
import {
  applyConfig as ipcApplyConfig,
  selectInstrument as ipcSelectInstrument,
  selectTuning as ipcSelectTuning,
  setCapo as ipcSetCapo,
  setTemperament as ipcSetTemperament,
  setInputDevice as ipcSetInputDevice,
  setLowRange as ipcSetLowRange,
  setReference as ipcSetReference,
  setSensitivity as ipcSetSensitivity,
  setTolerance as ipcSetTolerance,
  setGateDb as ipcSetGateDb,
  getSettings as ipcGetSettings,
  saveSettings as ipcSaveSettings,
} from '../ipc/commands';
import { catalog, tuningsByInstrument, tuningsFor } from './catalog';
import { customs } from './customs';

import { listening, manualStrings, startListening, stopListening } from './tuner';
export { getPlatform } from './tuner';

export const DEFAULT_SETTINGS: Settings = {
  referenceHz: 440,
  instrumentId: 'guitar',
  tuningId: 'standard_e',
  notation: 'latin',
  theme: 'system',
  language: 'ru',
  bigType: false,
  strobe: false,
  capo: 0,
  temperament: 'equal',
  autoAdvance: false,
  toleranceCents: 3,
  gateDb: -45,
  sensitivity: 'normal',
  lowRange: false,
  haptics: true,
  sound: false,
  inputDevice: null,
  onboardingDone: false,
};

export const settings = writable<Settings>({ ...DEFAULT_SETTINGS });

/** Последний выбранный строй на инструмент: возврат восстанавливает его (6.3.5). */
const lastTuning = new Map<string, string | null>();

export const currentInstrument = derived(
  [settings, catalog],
  ([s, c]): Instrument | null => c?.instruments.find((i) => i.id === s.instrumentId) ?? null,
);

export const currentTuning = derived(
  [settings, tuningsByInstrument],
  ([s, map]): Tuning | null =>
    (map.get(s.instrumentId) ?? []).find((t) => t.id === s.tuningId) ?? null,
);

/** Хроматический режим: струны скрыты полностью (ФТ-06, D-6). */
export const showStrings = derived(currentInstrument, (i) => i?.kind === 'Stringed');

// ---- сохранение (5.2): debounce 300 мс, кроме первого заполнения из файла

let hydrated = false;
let saveTimer: ReturnType<typeof setTimeout> | null = null;
export const settingsSaveError = writable<boolean>(false);

async function persistNow(): Promise<void> {
  if (saveTimer !== null) {
    clearTimeout(saveTimer);
    saveTimer = null;
  }
  try {
    await ipcSaveSettings(get(settings));
    settingsSaveError.set(false);
  } catch (e) {
    console.error('saveSettings failed:', e);
    settingsSaveError.set(true);
  }
}

function scheduleSave(): void {
  if (!hydrated) return; // первичное наполнение из файла назад не пишем
  if (saveTimer !== null) clearTimeout(saveTimer);
  saveTimer = setTimeout(() => {
    saveTimer = null;
    void persistNow();
  }, 300);
}

/** Немедленно сохранить текущие настройки на диск (отменяя отложенный таймер). */
export async function flushSettingsSave(): Promise<void> {
  await persistNow();
}

/** Загрузка сохранённых настроек (старт приложения, после loadCatalog). */
export async function loadSettings(): Promise<void> {
  try {
    const stored = await ipcGetSettings();
    settings.set({
      ...DEFAULT_SETTINGS,
      ...stored,
      inputDevice: stored.inputDevice ?? null,
    });
    lastTuning.set(stored.instrumentId, stored.tuningId);
  } catch {
    // Нет IPC или хранилища — остаёмся на дефолтах.
  } finally {
    hydrated = true;
  }
}

/** Отправить настройки в движок атомарно одним IPC-вызовом (P1-1)
 *  и синхронизировать нормализованные значения обратно в стор. */
export async function applySettingsToEngine(): Promise<void> {
  const s = get(settings);
  let tuning: Tuning | null = null;
  if (s.instrumentId !== 'chromatic') {
    const list = tuningsFor(s.instrumentId);
    const found = list.find((t) => t.id === s.tuningId) ?? list.find((t) => t.built_in) ?? null;
    if (found) {
      if (found.id !== s.tuningId) {
        settings.update((x) => ({ ...x, tuningId: found.id }));
        lastTuning.set(s.instrumentId, found.id);
      }
      tuning = found;
    }
  }
  manualStrings.set([]);
  const cfg: ConfigDto = {
    tuning: tuning
      ? { id: tuning.id, instrument_id: tuning.instrument_id, strings: tuning.strings }
      : null,
    referenceHz: s.referenceHz,
    toleranceCents: s.toleranceCents,
    gateDb: s.gateDb,
    sensitivity: s.sensitivity,
    lowRange: s.lowRange,
    capo: s.capo,
    temperament: s.temperament,
    manualString: null,
  };
  await Promise.all([ipcSetInputDevice(s.inputDevice), ipcApplyConfig(cfg)]).then(([, eff]) => {
    if (eff) {
      settings.update((x) => ({
        ...x,
        referenceHz: eff.referenceHz,
        capo: eff.capo,
        gateDb: (eff.gateDb === -55 || eff.gateDb === -45 || eff.gateDb === -35
          ? eff.gateDb
          : -45) as Settings['gateDb'],
        toleranceCents: (eff.toleranceCents === 2 || eff.toleranceCents === 3 || eff.toleranceCents === 5
          ? eff.toleranceCents
          : x.toleranceCents) as Settings['toleranceCents'],
      }));
    }
  });
}

export function selectInstrument(id: string): void {
  const list = tuningsFor(id);
  const remembered = lastTuning.get(id);
  const tuningId =
    remembered !== undefined && list.some((t) => t.id === remembered)
      ? remembered
      : (list[0]?.id ?? null);
  lastTuning.set(id, tuningId);
  settings.update((s) => ({ ...s, instrumentId: id, tuningId }));
  manualStrings.set([]);
  scheduleSave();
  // Движок: хроматика убирает строй, иначе — строй целиком (и встроенный,
  // и пользовательский: объект есть в каталоге UI, D-7).
  if (tuningId === null) {
    void ipcSelectInstrument(id);
  } else {
    const tuning = list.find((t) => t.id === tuningId);
    if (tuning) void ipcSelectTuning(tuning);
  }
}

export function selectTuning(instrumentId: string, tuningId: string): void {
  lastTuning.set(instrumentId, tuningId);
  settings.update((s) => ({ ...s, instrumentId, tuningId }));
  manualStrings.set([]);
  scheduleSave();
  const tuning = tuningsFor(instrumentId).find((t) => t.id === tuningId);
  if (tuning) void ipcSelectTuning(tuning);
}

export function setReference(hz: number): void {
  const clamped = clampReference(hz);
  settings.update((s) => ({ ...s, referenceHz: clamped }));
  scheduleSave();
  void ipcSetReference(clamped);
}

/** Универсальный сеттер для SettingsSheet: синхронизирует движок там,
 * где настройка влияет на DSP; всё сохраняется в файл. */
export function updateSetting<K extends keyof Settings>(key: K, value: Settings[K]): void {
  settings.update((s) => ({ ...s, [key]: value }));
  scheduleSave();
  switch (key) {
    case 'referenceHz':
      void ipcSetReference(value as number);
      break;
    case 'toleranceCents':
      void ipcSetTolerance(value as number);
      break;
    case 'gateDb':
      void ipcSetGateDb(value as number);
      break;
    case 'sensitivity':
      void ipcSetSensitivity(value as Sensitivity);
      break;
    case 'lowRange':
      void ipcSetLowRange(value as boolean);
      break;
    case 'capo':
      void ipcSetCapo(value as number);
      break;
    case 'temperament':
      void ipcSetTemperament(value as Temperament);
      break;
    case 'inputDevice':
      void ipcSetInputDevice(value as string | null);
      break;
  }
}

export function resetSettings(): void {
  const hadCustomDevice = get(settings).inputDevice !== null;
  lastTuning.clear();
  settings.set({ ...DEFAULT_SETTINGS });
  scheduleSave();
  // Движок — к дефолту атомарно (P1-1): Standard E, A4 440, допуск 3, автоопределение струны.
  const std = tuningsFor(DEFAULT_SETTINGS.instrumentId).find(
    (t) => t.id === DEFAULT_SETTINGS.tuningId,
  );
  manualStrings.set([]);
  void ipcSetInputDevice(null);
  void ipcApplyConfig({
    tuning: std ? { id: std.id, instrument_id: std.instrument_id, strings: std.strings } : null,
    referenceHz: DEFAULT_SETTINGS.referenceHz,
    toleranceCents: DEFAULT_SETTINGS.toleranceCents,
    gateDb: DEFAULT_SETTINGS.gateDb,
    sensitivity: DEFAULT_SETTINGS.sensitivity,
    lowRange: DEFAULT_SETTINGS.lowRange,
    capo: DEFAULT_SETTINGS.capo,
    temperament: DEFAULT_SETTINGS.temperament,
    manualString: null,
  });
  if (hadCustomDevice && get(listening)) {
    void stopListening().then(() => startListening());
  }
}

export function customPresetsFor(instrumentId: string): Tuning[] {
  return tuningsFor(instrumentId).filter((t) => !t.built_in);
}
