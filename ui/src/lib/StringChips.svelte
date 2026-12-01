<script lang="ts">
  //! Чипы струн (6.3.6): буквы без октав, активная латунная с подчёркиванием,
  //! унисон-пара подсвечивается целиком; в хроматике компонент не рендерится.
  import { stringLetters } from '../lib/notes';
  import { t } from '../lib/i18n';
  import type { Language, Notation, Tuning } from '../lib/types';

  let {
    tuning,
    active,
    notation,
    lang,
    onSelect,
  }: {
    tuning: Tuning;
    active: number[];
    notation: Notation;
    lang: Language;
    onSelect: (indices: number[], midi: number) => void;
  } = $props();

  const letters = $derived(stringLetters(tuning.strings, notation, lang));
  // Слева направо от 1-й (верхней) струны к самой нижней, чтобы совпадало с клавишами 1..8.
  const ordered = $derived(
    tuning.strings
      .map((midi, i) => ({ midi, i, label: letters[i] }))
      .reverse(),
  );
  const indicesOf = (midi: number) =>
    tuning.strings.map((m, i) => (m === midi ? i : -1)).filter((i) => i >= 0);
</script>

<div class="strings" role="group" aria-label={t(lang, 'strings')}>
  {#each ordered as item}
    <button
      class="str"
      class:on={active.includes(item.i)}
      aria-label={`${t(lang, 'aria_string')} ${item.label}`}
      aria-pressed={active.includes(item.i)}
      onclick={() => onSelect(indicesOf(item.midi), item.midi)}
    >{item.label}</button>
  {/each}
</div>