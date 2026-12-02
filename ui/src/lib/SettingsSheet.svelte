<script lang="ts">
  //! Настройки (6.6): 3 компактные вкладки — «Тюнер», «Вид», «О программе».
  import Sheet from './Sheet.svelte';
  import { t } from '../lib/i18n';
  import type { GateDb, Language, Notation, Settings, Temperament, Theme, Tolerance } from '../lib/types';
  import {
    getPlatform,
    resetSettings,
    settings,
    settingsSaveError,
    updateSetting,
  } from '../stores/settings';
  import { listening, startListening, stopListening } from '../stores/tuner';
  import { closeOverlay } from '../stores/overlay';
  import { getInputDevices, saveSettings, setInputDevice } from '../ipc/commands';
  import { get } from 'svelte/store';
  import { onDestroy, onMount } from 'svelte';
  import { getVersion } from '@tauri-apps/api/app';

  const s = $derived($settings);
  const lang = $derived(s.language);

  let tab = $state<'tuner' | 'display' | 'about'>('tuner');
  let platform = $state<string>('desktop');
  let devices = $state<string[]>([]);
  let appVersion = $state<string>('—');
  let confirmReset = $state(false);
  let resetSeconds = $state(3);
  let resetInterval: ReturnType<typeof setInterval> | null = null;

  function clearResetTimer() {
    if (resetInterval !== null) {
      clearInterval(resetInterval);
      resetInterval = null;
    }
  }

  function cancelReset() {
    clearResetTimer();
    confirmReset = false;
  }

  function onResetClick() {
    if (!confirmReset) {
      confirmReset = true;
      resetSeconds = 3;
      clearResetTimer();
      resetInterval = setInterval(() => {
        if (resetSeconds <= 1) {
          cancelReset();
        } else {
          resetSeconds -= 1;
        }
      }, 1000);
      return;
    }
    cancelReset();
    resetSettings();
  }

  onDestroy(clearResetTimer);

  onMount(() => {
    void getVersion()
      .then((v) => {
        appVersion = v;
      })
      .catch(() => {});
    void getPlatform().then((p) => {
      platform = p;
    });
    void getInputDevices().then((devs) => {
      devices = devs;
    });
  });

  function set<K extends keyof typeof s>(key: K, value: (typeof s)[K]) {
    // updateSetting синхронизирует движок там, где настройка влияет на DSP.
    updateSetting(key, value);
  }

  async function onDeviceChange(e: Event & { currentTarget: HTMLSelectElement }) {
    const val = e.currentTarget.value;
    const newDevice = val.trim() === '' ? null : val;
    set('inputDevice', newDevice);
    await setInputDevice(newDevice);
    await saveSettings(get(settings));
    if (get(listening)) {
      await stopListening();
      await startListening();
    }
  }
</script>

<Sheet title={t(lang, 'settings')} {lang} onClose={closeOverlay}>
  <div class="tabs seg" role="tablist" aria-label={t(lang, 'settings')}>
    <button
      role="tab"
      aria-selected={tab === 'tuner'}
      class:on={tab === 'tuner'}
      onclick={() => (tab = 'tuner')}
    >{t(lang, 'tab_tuner')}</button>
    <button
      role="tab"
      aria-selected={tab === 'display'}
      class:on={tab === 'display'}
      onclick={() => (tab = 'display')}
    >{t(lang, 'tab_display')}</button>
    <button
      role="tab"
      aria-selected={tab === 'about'}
      class:on={tab === 'about'}
      onclick={() => (tab = 'about')}
    >{t(lang, 'tab_about')}</button>
  </div>

  {#if tab === 'tuner'}
    <div class="row">
      <span class="lbl">{t(lang, 'capo')}</span>
      <span class="seg">
        <button
          aria-label="−"
          disabled={s.capo <= -6}
          onclick={() => set('capo', Math.max(-6, s.capo - 1))}
        >−</button>
        <span class="capo-val">{s.capo === 0 ? t(lang, 'capo_off') : (s.capo > 0 ? `+${s.capo}` : `${s.capo}`)}</span>
        <button
          aria-label="+"
          disabled={s.capo >= 12}
          onclick={() => set('capo', Math.min(12, s.capo + 1))}
        >+</button>
      </span>
    </div>
    <div class="row">
      <span class="lbl">{t(lang, 'temperament')}</span>
      <span class="seg">
        {#each [['equal', 'temp_equal'], ['sweetened', 'temp_sweetened'], ['just_fifths', 'temp_just_fifths']] as [val, key]}
          <button
            class:on={s.temperament === val}
            aria-pressed={s.temperament === val}
            onclick={() => set('temperament', val as Temperament)}
          >{t(lang, key as 'temp_equal')}</button>
        {/each}
      </span>
    </div>
    <div class="row">
      <span class="lbl">{t(lang, 'auto_advance')}</span>
      <button
        class="switch"
        role="switch"
        aria-checked={s.autoAdvance}
        aria-label={t(lang, 'auto_advance')}
        onclick={() => set('autoAdvance', !s.autoAdvance)}
      ></button>
    </div>

    {#if platform !== 'android'}
      <div class="row">
        <span class="lbl">{t(lang, 'input_device')}</span>
        <select
          class="device-select"
          aria-label={t(lang, 'input_device')}
          value={s.inputDevice ?? ''}
          onchange={onDeviceChange}
        >
          <option value="">{t(lang, 'input_default')}</option>
          {#each devices as dev}
            <option value={dev}>{dev}</option>
          {/each}
          {#if s.inputDevice && !devices.includes(s.inputDevice)}
            <option value={s.inputDevice}>{s.inputDevice} {t(lang, 'device_not_found')}</option>
          {/if}
        </select>
      </div>
    {/if}
    <div class="row">
      <span class="lbl">{t(lang, 'tolerance')}</span>
      <span class="seg">
        {#each [2, 3, 5] as tol}
          <button class:on={s.toleranceCents === tol} aria-pressed={s.toleranceCents === tol} onclick={() => set('toleranceCents', tol as Tolerance)}>{tol}</button>
        {/each}
      </span>
    </div>
    <div class="row">
      <span class="lbl">{t(lang, 'sensitivity')}</span>
      <span class="seg">
        {#each ['low', 'normal', 'high'] as se}
          <button class:on={s.sensitivity === se} aria-pressed={s.sensitivity === se} onclick={() => set('sensitivity', se as Settings['sensitivity'])}>{t(lang, `sens_${se}` as 'sens_low')}</button>
        {/each}
      </span>
    </div>
    <div class="row">
      <span class="lbl">{t(lang, 'gate_db')}</span>
      <span class="seg">
        {#each [[-55, 'gate_quiet'], [-45, 'gate_std'], [-35, 'gate_loud']] as [db, key]}
          <button class:on={s.gateDb === db} aria-pressed={s.gateDb === db} onclick={() => set('gateDb', db as GateDb)}>{t(lang, key as 'gate_quiet')}</button>
        {/each}
      </span>
    </div>
    {#if platform === 'android'}
      <div class="row">
        <span class="lbl">{t(lang, 'haptics')}</span>
        <button class="switch" role="switch" aria-checked={s.haptics} aria-label={t(lang, 'haptics')} onclick={() => set('haptics', !s.haptics)}></button>
      </div>
    {/if}
    <div class="row">
      <span class="lbl">{t(lang, 'sound')}</span>
      <button class="switch" role="switch" aria-checked={s.sound} aria-label={t(lang, 'sound')} onclick={() => set('sound', !s.sound)}></button>
    </div>
  {:else if tab === 'display'}
    <div class="row">
      <span class="lbl">{t(lang, 'notation')}</span>
      <span class="seg">
        <button class:on={s.notation === 'latin'} aria-pressed={s.notation === 'latin'} onclick={() => set('notation', 'latin' as Notation)}>{t(lang, 'notation_latin')}</button>
        <button class:on={s.notation === 'solfeggio'} aria-pressed={s.notation === 'solfeggio'} onclick={() => set('notation', 'solfeggio' as Notation)}>{t(lang, 'notation_solf')}</button>
      </span>
    </div>
    <div class="row">
      <span class="lbl">{t(lang, 'theme')}</span>
      <span class="seg">
        {#each ['system', 'light', 'dark'] as th}
          <button class:on={s.theme === th} aria-pressed={s.theme === th} onclick={() => set('theme', th as Theme)}>{t(lang, `theme_${th}` as 'theme_system')}</button>
        {/each}
      </span>
    </div>
    <div class="row">
      <span class="lbl">{t(lang, 'language')}</span>
      <span class="seg">
        <button class:on={s.language === 'ru'} aria-pressed={s.language === 'ru'} onclick={() => set('language', 'ru' as Language)}>Русский</button>
        <button class:on={s.language === 'en'} aria-pressed={s.language === 'en'} onclick={() => set('language', 'en' as Language)}>English</button>
      </span>
    </div>
    <div class="row">
      <span class="lbl">{t(lang, 'big_type')}</span>
      <button class="switch" role="switch" aria-checked={s.bigType} aria-label={t(lang, 'big_type')} onclick={() => set('bigType', !s.bigType)}></button>
    </div>
    <div class="row">
      <span class="lbl">{t(lang, 'strobe')}</span>
      <button class="switch" role="switch" aria-checked={s.strobe} aria-label={t(lang, 'strobe')} onclick={() => set('strobe', !s.strobe)}></button>
    </div>
  {:else}
    <p class="about">
      ZeroCent · {t(lang, 'version')} {appVersion} · {t(lang, 'unsigned')}<br />
      {t(lang, 'licenses')} · {t(lang, 'privacy')}
    </p>
    {#if $settingsSaveError}
      <p class="err" role="status">{t(lang, 'settings_save_error')}</p>
    {/if}
    <div class="actions" style="justify-content:flex-start; gap: 8px;">
      <button class="btn danger" onclick={onResetClick}>
        {confirmReset ? `${t(lang, 'reset_confirm')} (${resetSeconds})` : t(lang, 'reset')}
      </button>
      {#if confirmReset}
        <button class="btn ghost" onclick={cancelReset}>{t(lang, 'cancel')}</button>
      {/if}
    </div>
  {/if}
</Sheet>

<style>
  .tabs {
    display: grid;
    grid-template-columns: repeat(3, 1fr);
    width: 100%;
    margin-bottom: 10px;
  }
  .device-select {
    background: var(--panel2);
    border: 1px solid var(--line);
    border-radius: 8px;
    padding: 8px 10px;
    font: 400 13px var(--flex);
    color: var(--text);
    max-width: 240px;
  }
</style>
