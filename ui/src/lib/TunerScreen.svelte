<script lang="ts">
  //! Экран «Тюнер» (6.3): один экран — одно число; статус без дубля центов.
  import { onDestroy, onMount, untrack } from 'svelte';
  import { get } from 'svelte/store';
  import { openUrl } from '@tauri-apps/plugin-opener';
  import CentsGauge from './CentsGauge.svelte';
  import StrobeGauge from './StrobeGauge.svelte';
  import StabilitySparkline from './StabilitySparkline.svelte';
  import LevelMeter from './LevelMeter.svelte';
  import StringChips from './StringChips.svelte';
  import { fmtCents, fmtHz, resolveMicSettingsTarget } from '../lib/format';
  import { t } from '../lib/i18n';
  import { noteLetter, noteOctave } from '../lib/notes';
  import {
    fetchNoteHz,
    fetchStringTargets,
    playTone,
    playingTone,
    targetHzForNote,
    temperamentOffsetCents,
  } from '../lib/tone';
  import { instrumentName, tuningName, type StringTarget } from '../lib/types';
  import {
    currentInstrument,
    currentTuning,
    setReference,
    settings,
    showStrings,
    updateSetting,
  } from '../stores/settings';
  import { listening, manualStrings, selectString, startListening, starting, toggleListening, tuner } from '../stores/tuner';
  import { getPlatform } from '../stores/settings';
  import { openAppSettings } from '../ipc/commands';
  import { overlay, openOverlay } from '../stores/overlay';

  const s = $derived($settings);
  const lang = $derived(s.language);
  const inst = $derived($currentInstrument);
  const tun = $derived($currentTuning);
  const st = $derived($tuner);
  const stringsVisible = $derived($showStrings && tun !== null);

  const baseChipLabel = $derived(
    inst === null
      ? ''
      : inst.kind === 'Chromatic' || tun === null
        ? instrumentName(inst, lang)
        : `${instrumentName(inst, lang)} · ${tuningName(tun, lang)}`,
  );
  const chipLabel = $derived(
    s.capo === 0
      ? baseChipLabel
      : `${baseChipLabel} · ${t(lang, 'capo_short')} ${s.capo > 0 ? `+${s.capo}` : s.capo}`,
  );

  let centsHistory = $state<number[]>([]);
  $effect(() => {
    if ((st.kind === 'tracking' || st.kind === 'intune') && st.cents !== null) {
      const cents = st.cents;
      const prev = untrack(() => centsHistory);
      const next = [...prev, cents];
      centsHistory = next.length > 40 ? next.slice(next.length - 40) : next;
    } else if (st.kind === 'silent') {
      if (untrack(() => centsHistory.length > 0)) {
        centsHistory = [];
      }
    }
  });

  let stringTargets = $state<StringTarget[]>([]);
  $effect(() => {
    const curTun = tun;
    if (!curTun) {
      stringTargets = [];
      return;
    }
    let cancelled = false;
    void fetchStringTargets(curTun, s.referenceHz, s.capo, s.temperament).then((res) => {
      if (!cancelled) stringTargets = res;
    });
    return () => {
      cancelled = true;
    };
  });

  const toneHz = $derived.by(() => {
    if ($manualStrings.length > 0 && tun !== null) {
      const idx = $manualStrings[$manualStrings.length - 1];
      const coreTarget = stringTargets[idx]?.hz;
      if (coreTarget !== undefined) return coreTarget;
      const midi = tun.strings[idx];
      if (midi !== undefined) {
        const off = temperamentOffsetCents(s.temperament, tun.strings, idx);
        return targetHzForNote(midi, s.referenceHz, s.capo, off);
      }
    }
    return st.targetHz ?? s.referenceHz;
  });
  const isTonePlaying = $derived($playingTone !== null);

  let intonationOpen = $state(false);
  let openMidi = $state<number | null>(null);
  let openTargetHz = $state<number | null>(null);
  let open12Hz = $state<number | null>(null);
  let openCents = $state<number | null>(null);
  let fret12Cents = $state<number | null>(null);
  let fret12Locked = $state(false);

  $effect(() => {
    if (openMidi === null || openTargetHz !== null) {
      open12Hz = null;
      return;
    }
    let cancelled = false;
    void fetchNoteHz(openMidi + 12, s.referenceHz).then((hz) => {
      if (!cancelled) open12Hz = hz;
    });
    return () => {
      cancelled = true;
    };
  });

  function resetIntonation() {
    openMidi = null;
    openTargetHz = null;
    open12Hz = null;
    openCents = null;
    fret12Cents = null;
    fret12Locked = false;
  }

  let lastIntonationKey = '';
  $effect(() => {
    const key = `${s.instrumentId}:${tun?.id ?? ''}`;
    if (key !== lastIntonationKey) {
      lastIntonationKey = key;
      if (untrack(() => intonationOpen)) {
        resetIntonation();
      }
    }
  });

  $effect(() => {
    if (!intonationOpen) return;
    if ((st.kind === 'tracking' || st.kind === 'intune') && st.cents !== null && st.noteMidi !== null) {
      const curOpenCents = untrack(() => openCents);
      const curOpenMidi = untrack(() => openMidi);
      const curOpenTargetHz = untrack(() => openTargetHz);
      if (curOpenCents === null && st.kind === 'intune') {
        openCents = st.cents;
        openMidi = st.noteMidi;
        openTargetHz = st.targetHz;
        // Снимаем ручную блокировку струны, иначе 12-й лад (+1200 центов) будет отброшен как чужая нота.
        if (untrack(() => $manualStrings.length > 0)) {
          selectString([], 0);
        }
      } else if (
        curOpenCents !== null &&
        curOpenMidi !== null &&
        !untrack(() => fret12Locked) &&
        st.f0 !== null
      ) {
        const expected12Hz =
          curOpenTargetHz !== null
            ? curOpenTargetHz * 2
            : (untrack(() => open12Hz) ?? targetHzForNote(curOpenMidi + 12, s.referenceHz, 0));
        const centsFrom12 = 1200 * Math.log2(st.f0 / expected12Hz);
        if (Math.abs(centsFrom12) <= 60) {
          fret12Cents = Math.round(centsFrom12 * 10) / 10;
        }
      }
    }
  });

  const intonationHint = $derived.by(() => {
    if (openCents === null) return t(lang, 'intonation_open_hint');
    if (fret12Cents === null) return t(lang, 'intonation_12_hint');
    const delta = fret12Cents - openCents;
    if (Math.abs(delta) <= s.toleranceCents) return t(lang, 'intonation_ok');
    return delta > 0
      ? `${t(lang, 'intonation_saddle_back')} (${fmtCents(delta)})`
      : `${t(lang, 'intonation_saddle_fwd')} (${fmtCents(delta)})`;
  });

  const idle = $derived(st.kind === 'silent' || st.kind === 'error' || st.kind === 'nopermission');
  const inTune = $derived(st.kind === 'intune');
  const letter = $derived(
    idle || st.noteMidi === null ? '—' : noteLetter(st.noteMidi, s.notation, lang),
  );
  const octave = $derived(st.noteMidi === null ? null : noteOctave(st.noteMidi));

  const statusKey = $derived(
    !$listening && st.kind === 'silent'
      ? 'paused'
      : st.kind === 'silent'
        ? 'listening'
        : st.kind === 'uncertain'
          ? st.noteMidi !== null
            ? 'hold'
            : 'play_one'
          : st.kind === 'intune'
            ? 'in_tune'
            : st.cents === null
              ? 'listening'
              : st.cents < 0
                ? 'below'
                : st.cents > 0
                  ? 'above'
                  : 'even',
  );

  /** 6.7: Space — глобальный старт/стоп (rev 6.3); `1..8` — ручная струна (повтор — авто);
   *  ↑/↓ — A4 ±0,1. В полях ввода и при открытом листе не перехватываем. */
  function onKeyDown(e: KeyboardEvent): void {
    const target = e.target as HTMLElement | null;
    const inField = target !== null && /^(INPUT|SELECT|TEXTAREA)$/.test(target.tagName);
    if (inField || e.metaKey || e.ctrlKey || e.altKey) return;
    const sheetOpen = get(overlay) !== null;

    if (e.code === 'Space' || e.key === ' ') {
      // Space — глобальный старт/стоп (6.7, rev 6.3).
      if (e.repeat || sheetOpen) return;
      e.preventDefault();
      (document.activeElement as HTMLElement | null)?.blur();
      void toggleListening();
      return;
    }
    if (sheetOpen) return;

    // e.code — физическая клавиша: работает и в русской раскладке.
    // 1..8 соответствуют струнам слева направо (от 1-й струны к нижней).
    if (/^Digit[1-8]$/.test(e.code)) {
      if (e.repeat || !tun) return; // хроматика без струн — игнор
      const pos = Number(e.code.slice(5)) - 1;
      if (pos >= tun.strings.length) return;
      const index = tun.strings.length - 1 - pos;
      e.preventDefault();
      const midi = tun.strings[index];
      const indices = tun.strings.map((m, j) => (m === midi ? j : -1)).filter((j) => j >= 0);
      selectString(indices, midi);
      return;
    }

    if (e.code === 'ArrowUp' || e.code === 'ArrowDown') {
      e.preventDefault();
      const step = e.code === 'ArrowUp' ? 0.1 : -0.1;
      setReference(Math.round((s.referenceHz + step) * 10) / 10);
    }
  }

  let canOpenMicSettings = $state(false);
  let platformName = $state<'android' | 'desktop'>('desktop');
  let micSilentHint = $state(false);
  let silentTimer: ReturnType<typeof setTimeout> | null = null;

  onMount(() => {
    window.addEventListener('keydown', onKeyDown);
    void getPlatform()
      .then((p) => {
        platformName = p;
        canOpenMicSettings = resolveMicSettingsTarget(p, navigator.userAgent) !== null;
      })
      .catch(() => {});
  });
  onDestroy(() => {
    window.removeEventListener('keydown', onKeyDown);
    if (silentTimer !== null) clearTimeout(silentTimer);
  });

  $effect(() => {
    if ($listening && platformName !== 'android' && st.kind === 'silent' && st.db <= -175) {
      if (silentTimer === null && !untrack(() => micSilentHint)) {
        silentTimer = setTimeout(() => {
          silentTimer = null;
          micSilentHint = true;
        }, 6000);
      }
    } else {
      if (silentTimer !== null) {
        clearTimeout(silentTimer);
        silentTimer = null;
      }
      if (untrack(() => micSilentHint)) {
        micSilentHint = false;
      }
    }
  });

  /** Настройки доступа к микрофону: macOS — Privacy_Microphone, Windows — Privacy, Android — настройки приложения (7.2). */
  function openMicSettings(): void {
    void getPlatform().then((p) => {
      const target = resolveMicSettingsTarget(p, navigator.userAgent);
      if (target === 'android') {
        void openAppSettings();
      } else if (target !== null) {
        void openUrl(target);
      }
    });
  }
  let displayCents = $state<number | null>(null);
  let lastCentsAt = 0;
  let trailingCentsTimer: ReturnType<typeof setTimeout> | null = null;
  $effect(() => {
    if (trailingCentsTimer !== null) {
      clearTimeout(trailingCentsTimer);
      trailingCentsTimer = null;
    }
    if (st.kind === 'uncertain' || st.cents === null || idle) {
      if (untrack(() => displayCents !== null)) {
        displayCents = null;
      }
      lastCentsAt = 0;
      return;
    }
    const nextCents = st.cents;
    const now = performance.now();
    const prev = untrack(() => displayCents);
    const elapsed = now - lastCentsAt;
    if (
      prev === null ||
      st.kind === 'intune' ||
      Math.abs(nextCents - prev) >= 3 ||
      elapsed >= 90
    ) {
      displayCents = nextCents;
      lastCentsAt = now;
    } else {
      trailingCentsTimer = setTimeout(() => {
        trailingCentsTimer = null;
        displayCents = nextCents;
        lastCentsAt = performance.now();
      }, 90 - elapsed);
    }
    return () => {
      if (trailingCentsTimer !== null) {
        clearTimeout(trailingCentsTimer);
        trailingCentsTimer = null;
      }
    };
  });

  let liveText = $state('');
  let lastLiveKey = '';
  $effect(() => {
    if (st.kind === 'intune' && st.noteMidi !== null) {
      const key = `in:${st.noteMidi}`;
      if (key !== lastLiveKey) {
        lastLiveKey = key;
        liveText = `${letter}${octave ?? ''} ${t(lang, 'in_tune')}`;
      }
    } else if (st.kind === 'tracking' && st.noteMidi !== null) {
      const key = `tr:${st.noteMidi}`;
      if (key !== lastLiveKey) {
        lastLiveKey = key;
        liveText = `${letter}${octave ?? ''}`;
      }
    } else if (st.kind === 'silent') {
      lastLiveKey = '';
      liveText = '';
    }
  });
</script>

<div class="tuner-col">
  <span class="sr-only" aria-live="polite" aria-atomic="true">{liveText}</span>
  <div class="topbar">
    <button
      class="chip"
      aria-label={`${t(lang, 'instrument_tuning')}: ${chipLabel}`}
      onclick={() => openOverlay('instrument')}
    >
      <span class="k">{chipLabel}</span><span class="chev"></span>
    </button>
    <div class="top-right">
      <button
        class="chip a4"
        aria-label={`${t(lang, 'reference')}: A4 ${fmtHz(s.referenceHz, lang)} ${t(lang, 'hz')}`}
        onclick={() => openOverlay('reference')}
      >
        <span class="k">A4</span><span class="v">{fmtHz(s.referenceHz, lang)}</span><span class="k">{t(lang, 'hz')}</span>
      </button>
      <button class="icon-btn" aria-label={t(lang, 'settings')} onclick={() => openOverlay('settings')}>
        <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
          <path d="M9.594 3.94c.09-.542.56-.94 1.11-.94h2.593c.55 0 1.02.398 1.11.94l.213 1.281c.063.374.313.686.645.87.074.04.147.083.22.127.324.196.72.257 1.075.124l1.217-.456a1.125 1.125 0 0 1 1.37.49l1.296 2.247a1.125 1.125 0 0 1-.26 1.431l-1.003.827c-.293.24-.438.613-.431.992a6.759 6.759 0 0 1 0 .255c-.007.378.138.75.43.99l1.005.828c.424.35.534.954.26 1.43l-1.298 2.247a1.125 1.125 0 0 1-1.369.491l-1.217-.456c-.355-.133-.75-.072-1.076.124a6.57 6.57 0 0 1-.22.128c-.331.183-.581.495-.644.869l-.213 1.28c-.09.543-.56.941-1.11.941h-2.594c-.55 0-1.019-.398-1.11-.94l-.213-1.281c-.062-.374-.312-.686-.644-.87a6.52 6.52 0 0 1-.22-.127c-.325-.196-.72-.257-1.076-.124l-1.217.456a1.125 1.125 0 0 1-1.369-.49l-1.297-2.247a1.125 1.125 0 0 1 .26-1.431l1.004-.827c.292-.24.437-.613.43-.992a6.932 6.932 0 0 1 0-.255c.007-.378-.138-.75-.43-.99l-1.004-.828a1.125 1.125 0 0 1-.26-1.43l1.297-2.247a1.125 1.125 0 0 1 1.37-.491l1.216.456c.356.133.751.072 1.076-.124.072-.044.146-.087.22-.128.332-.183.582-.495.644-.869l.214-1.281z"/>
          <path d="M15 12a3 3 0 1 1-6 0 3 3 0 0 1 6 0z"/>
        </svg>
      </button>
    </div>
  </div>

  {#if st.kind === 'error' || st.kind === 'nopermission'}
    <div class="state-screen">
      <h2>{st.kind === 'error' ? t(lang, 'error_title') : t(lang, 'perm_title')}</h2>
      <p>{st.kind === 'error' ? t(lang, 'error_text') : t(lang, 'perm_text')}</p>
      <button class="btn primary" onclick={() => void startListening()}>{t(lang, 'retry')}</button>
      {#if st.kind === 'nopermission' && canOpenMicSettings}
        <button class="btn" onclick={openMicSettings}>{t(lang, 'perm_settings')}</button>
      {/if}
    </div>
  {:else}
    <div class="center" class:in-tune-text={inTune}>
      <div class="notewrap">
        <span
          class="note"
          class:in-tune={inTune}
          class:dim={st.kind === 'uncertain'}
          class:empty={idle}
          aria-label={`${t(lang, 'aria_note')} ${letter}${octave === null ? '' : ` ${octave}`}`}
        >{letter}</span>
        {#if octave !== null && !idle}
          <span class="oct">{octave}</span>
        {/if}
      </div>
      <div class="freq">
        <span class="val">{st.f0 === null ? '—' : fmtHz(st.f0, lang)}</span>
        <span class="unit">{t(lang, 'hz')}</span>
        <span class="sep">/</span>
        <span class="target">{st.targetHz === null ? '—' : fmtHz(st.targetHz, lang)}</span>
      </div>
      {#if s.strobe}
        <StrobeGauge
          cents={st.cents}
          dim={st.kind === 'uncertain'}
          {inTune}
          showNeedle={st.kind !== 'silent'}
          {lang}
        />
      {:else}
        <CentsGauge
          cents={st.cents}
          dim={st.kind === 'uncertain'}
          {inTune}
          showNeedle={st.kind !== 'silent'}
          toleranceCents={s.toleranceCents}
          {lang}
        />
      {/if}
      <div class="centsrow">
        <!-- 6.3.2: в Uncertain цифры скрыты — «—», подпись «центов» не показывается. -->
        <span class="cents" class:empty={idle || st.kind === 'uncertain'}>
          {st.kind === 'uncertain' || displayCents === null ? '—' : fmtCents(displayCents)}
        </span>
        <span class="centslbl" class:hidden={st.kind === 'silent' || st.kind === 'uncertain'}>
          {t(lang, 'cents')}
        </span>
      </div>
      {#if centsHistory.length >= 2 && !idle}
        <StabilitySparkline history={centsHistory} toleranceCents={s.toleranceCents} />
      {/if}
    </div>

    {#if stringsVisible && tun}
      <StringChips
        tuning={tun}
        active={st.stringIndices.length > 0 ? st.stringIndices : $manualStrings}
        notation={s.notation}
        {lang}
        onSelect={selectString}
      />
    {/if}

    {#if intonationOpen}
      <div class="intonation-bar">
        <span class="intonation-hint">{intonationHint}</span>
        {#if openCents === null && (st.kind === 'tracking' || st.kind === 'intune') && st.cents !== null && st.noteMidi !== null}
          <button
            class="listen"
            onclick={() => {
              openCents = st.cents;
              openMidi = st.noteMidi;
              openTargetHz = st.targetHz;
              if ($manualStrings.length > 0) {
                selectString([], 0);
              }
            }}
          >{t(lang, 'save')}</button>
        {:else if openCents !== null && openMidi !== null && !fret12Locked && (st.kind === 'tracking' || st.kind === 'intune') && st.f0 !== null}
          <button
            class="listen"
            onclick={() => {
              if (st.f0 !== null && openMidi !== null) {
                const expected12Hz =
                  openTargetHz !== null
                    ? openTargetHz * 2
                    : (open12Hz ?? targetHzForNote(openMidi + 12, s.referenceHz, 0));
                fret12Cents = Math.round(1200 * Math.log2(st.f0 / expected12Hz) * 10) / 10;
                fret12Locked = true;
              }
            }}
          >12</button>
        {/if}
        <button class="listen" onclick={resetIntonation}>{t(lang, 'intonation_reset')}</button>
      </div>
    {/if}

    {#if micSilentHint}
      <div class="hint-bar" role="status">
        <span>{t(lang, 'mic_silent_hint')}</span>
      </div>
    {:else if !s.onboardingDone}
      <div class="hint-bar" role="note">
        <span>{t(lang, 'onboarding_hint')}</span>
        <button class="listen" onclick={() => updateSetting('onboardingDone', true)}>
          {t(lang, 'onboarding_dismiss')}
        </button>
      </div>
    {/if}

    <div class="bottom">
      <div class="bottom-left">
        <button
          class="listen"
          class:on={$listening}
          aria-pressed={$listening}
          aria-busy={$starting}
          disabled={$starting}
          aria-label={t(lang, 'aria_listen')}
          onclick={() => void toggleListening()}
        >{$starting ? t(lang, 'opening_mic') : $listening ? t(lang, 'stop') : t(lang, 'listen')}</button>
        <button
          class="listen"
          class:on={isTonePlaying}
          aria-pressed={isTonePlaying}
          aria-label={t(lang, 'aria_tone')}
          onclick={() => void playTone(toneHz)}
        >{isTonePlaying ? t(lang, 'tone_stop') : t(lang, 'tone_play')}</button>
        {#if stringsVisible}
          <button
            class="listen"
            class:on={intonationOpen}
            aria-pressed={intonationOpen}
            aria-label={t(lang, 'aria_intonation')}
            onclick={() => {
              intonationOpen = !intonationOpen;
              if (!intonationOpen) resetIntonation();
            }}
          >{t(lang, 'intonation')}</button>
        {/if}
      </div>
      <!-- Движок шлёт уровень даже в «Слушаю…» — индикатор живой (ФТ-16). -->
      <LevelMeter db={st.db} {lang} />
      <div class="status" class:idle={st.kind === 'silent' || st.kind === 'uncertain'} class:tune={inTune}>
        <i class="dot"></i><span>{t(lang, statusKey)}</span>
      </div>
    </div>
  {/if}
</div>

<style>
  .sr-only {
    position: absolute;
    width: 1px;
    height: 1px;
    padding: 0;
    margin: -1px;
    overflow: hidden;
    clip: rect(0, 0, 0, 0);
    white-space: nowrap;
    border: 0;
  }
  .bottom-left {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 6px;
  }
  .intonation-bar {
    display: flex;
    align-items: center;
    justify-content: center;
    gap: 8px;
    padding: 6px 12px;
    border-radius: 10px;
    background: var(--panel2);
    font-size: 13px;
    color: var(--muted);
  }
  .intonation-hint {
    font-weight: 500;
    color: var(--text);
  }
  .hint-bar {
    display: flex;
    align-items: center;
    justify-content: center;
    flex-wrap: wrap;
    gap: 8px;
    padding: 6px 12px;
    border-radius: 10px;
    background: var(--panel2);
    border: 1px solid var(--line);
    font-size: 12px;
    color: var(--muted);
    text-align: center;
  }
</style>