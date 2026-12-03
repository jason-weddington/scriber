<script lang="ts">
  // One line of a meeting's notes: its runs as text, bold ones in <strong>.
  // Svelte escapes every run, so markup in the notes shows as text.
  import type { NotesRun } from './format';

  interface Props {
    runs: NotesRun[];
  }

  const { runs }: Props = $props();
</script>

{#each runs as run, i (i)}{#if run.bold}<strong>{run.text}</strong>{:else}{run.text}{/if}{/each}
