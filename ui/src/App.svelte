<script lang="ts">
  //! Оболочка: тема, язык, каталог из ядра, настройки и пресеты из storage,
  //! затем движок и прослушивание. Демо-панель — только DEV/?demo вне
  //! production (Prompt 1.3): в собранном приложении её нет.
  import { onMount } from 'svelte';
  import { get } from 'svelte/store';
  import DemoPanel from './lib/DemoPanel.svelte';
  import InstrumentSheet from './lib/InstrumentSheet.svelte';
  import ReferenceSheet from './lib/ReferenceSheet.svelte';
  import SettingsSheet from './lib/SettingsSheet.svelte';
  import TuningEditor from './lib/TuningEditor.svelte';
  import TunerScreen from './lib/TunerScreen.svelte';
  import { t } from './lib/i18n';
  import { catalogError, loadCatalog } from './stores/catalog';
  import { closeOverlay, overlay, openOverlay } from './stores/overlay';
  import { applySettingsToEngine, flushSettingsSave, loadSettings, settings } from './stores/settings';
  import { loadPresets } from './stores/customs';
  import {
    listening,
    startListening,
    starting,
    stopListening,
    tuner,
  } from './stores/tuner';
  import { hasMicPermission, onMenuSettings } from './ipc/commands';

  const s = $derived($settings);
  const showDemo =
    import.meta.env.DEV ||
    (import.meta.env.MODE !== 'production' &&
      new URLSearchParams(window.location.search).has('demo'));

  let systemLight = $state(false);
  onMount(() => {
    // Нативное «Настройки…» ⌘, открывает лист (6.7); в браузере тихо игнорируется.
    void onMenuSettings(() => openOverlay('settings')).catch(() => {});
    let destroyed = false;
    // Порядок старта (part 2): каталог → настройки → пресеты → движок → звук.
    void (async () => {
      try {
        await loadCatalog();
        if (destroyed || get(catalogError)) return; // без каталога не слушаем (как раньше)
        await loadSettings();
        await loadPresets();
        await applySettingsToEngine();
        if (!destroyed) {
          void startListening();
        }
      } catch (e) {
        console.error('startup failed:', e);
      }
    })();
    const mq = window.matchMedia('(prefers-color-scheme: light)');
    const apply = () => {
      systemLight = mq.matches;
    };
    apply();
    mq.addEventListener('change', apply);

    // Одна запись history на любой открытый оверлей: исключает гонку history.back()
    // при переходе InstrumentSheet -> TuningEditor (Android Back работает стабильно).
    let overlayHistoryPushed = false;
    let closedByPop = false;
    const onPopState = () => {
      if (get(overlay) !== null) {
        closedByPop = true;
        overlayHistoryPushed = false;
        closeOverlay();
      }
    };
    window.addEventListener('popstate', onPopState);
    const unsubOverlay = overlay.subscribe((cur) => {
      if (cur !== null && !overlayHistoryPushed) {
        try {
          window.history.pushState({ zerocentSheet: true }, '');
          overlayHistoryPushed = true;
          closedByPop = false;
        } catch {
          // Игнорируем в средах без history API.
        }
      } else if (cur === null && overlayHistoryPushed) {
        overlayHistoryPushed = false;
        if (!closedByPop && window.history.state?.zerocentSheet) {
          window.history.back();
        }
        closedByPop = false;
      }
    });

    // Жизненный цикл (7.1.4): onPause/hidden останавливает звук, onResume возобновляет.
    // Учитываем и активный старт ($starting), чтобы не запустить захват в фоне,
    // и сбрасываем несохранённые настройки на диск при уходе в фон / закрытии.
    let resumeOnVisible = false;
    const onVisibilityChange = () => {
      if (document.visibilityState === 'hidden') {
        void flushSettingsSave();
        resumeOnVisible = get(listening) || get(starting);
        if (resumeOnVisible) {
          void stopListening();
        }
      } else if (document.visibilityState === 'visible') {
        if (get(catalogError)) return;
        if (resumeOnVisible) {
          resumeOnVisible = false;
          void startListening();
        } else if (get(tuner).kind === 'nopermission') {
          void hasMicPermission()
            .then((granted) => {
              if (granted) void startListening();
            })
            .catch(() => {});
        }
      }
    };
    const onPageHide = () => {
      void flushSettingsSave();
    };
    document.addEventListener('visibilitychange', onVisibilityChange);
    window.addEventListener('pagehide', onPageHide);

    return () => {
      destroyed = true;
      unsubOverlay();
      window.removeEventListener('popstate', onPopState);
      window.removeEventListener('pagehide', onPageHide);
      mq.removeEventListener('change', apply);
      document.removeEventListener('visibilitychange', onVisibilityChange);
      void flushSettingsSave();
      void stopListening();
    };
  });

  const theme = $derived(s.theme === 'system' ? (systemLight ? 'light' : 'dark') : s.theme);
  $effect(() => {
    document.documentElement.dataset.theme = theme;
    document.documentElement.dataset.bigType = s.bigType ? '1' : '0';
    document.documentElement.lang = s.language;
  });
  async function retryCatalog(): Promise<void> {
    await loadCatalog();
    if (get(catalogError)) return;
    await loadSettings();
    await loadPresets();
    await applySettingsToEngine();
    void startListening();
  }
</script>

<div class="app-shell" class:big-type={s.bigType}>
  {#if $catalogError}
    <div class="state-screen">
      <h2>{t(s.language, 'catalog_error_title')}</h2>
      <p>{t(s.language, 'catalog_error')}</p>
      <button class="btn primary" onclick={() => void retryCatalog()}>{t(s.language, 'retry')}</button>
    </div>
  {:else}
    <TunerScreen />
  {/if}
</div>

{#if $overlay === 'instrument'}
  <InstrumentSheet />
{:else if $overlay === 'reference'}
  <ReferenceSheet />
{:else if $overlay === 'settings'}
  <SettingsSheet />
{:else if $overlay === 'editor'}
  <TuningEditor />
{/if}

{#if showDemo}
  <DemoPanel />
{/if}
