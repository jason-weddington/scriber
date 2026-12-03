<script lang="ts">
  // A meeting's notes (notes.md), drawn from notesBlocks in format.ts:
  // headings, bullet lists, bold runs and paragraphs. Every piece is plain
  // text that Svelte escapes (NotesRuns), so nothing in the notes (a model's
  // reply) is ever read as HTML. The region scrolls inside the note pane.
  import { notesBlocks } from './format';
  import NotesRuns from './NotesRuns.svelte';

  interface Props {
    notes: string;
  }

  const { notes }: Props = $props();

  const blocks = $derived(notesBlocks(notes));
</script>

<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
<div class="notes-body" role="region" aria-label="Meeting notes" tabindex="0">
  {#each blocks as block, i (i)}
    {#if block.kind === 'heading'}
      <svelte:element this={`h${String(block.level)}`}><NotesRuns runs={block.runs} /></svelte:element>
    {:else if block.kind === 'list'}
      <ul>
        {#each block.items as item, j (j)}
          <li><NotesRuns runs={item} /></li>
        {/each}
      </ul>
    {:else}
      <p><NotesRuns runs={block.runs} /></p>
    {/if}
  {/each}
</div>
