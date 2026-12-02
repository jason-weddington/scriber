<script lang="ts">
  // The word-level changes from Whisper's text to the transcript (the core's
  // diff, crates/scriber-core/src/diff.rs), in the transcript box's place:
  // inserted words underlined in <ins>, deleted ones struck through in <del>,
  // each also tinted and preceded by a hidden "Added:" or "Removed:", so
  // nothing is told by colour alone. It scrolls inside itself. The markup
  // stays on one line: its whitespace is the text's (white-space: pre-wrap).
  import type { Change } from './types';

  const { parts }: { parts: Change[] } = $props();
</script>

<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
<div class="changes" role="region" aria-label="Changes from Whisper's text" tabindex="0">{#each parts as part, i (i)}{#if part.kind === 'inserted'}<ins><span class="visually-hidden">Added:&nbsp;</span>{part.text}</ins>{:else if part.kind === 'deleted'}<del><span class="visually-hidden">Removed:&nbsp;</span>{part.text}</del>{:else}{part.text}{/if}{/each}</div>
