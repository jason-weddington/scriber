<script lang="ts">
  // A library row's second line: the entry's local time, after a small
  // two-person glyph when it is a meeting (named "Meeting" for assistive tech).
  import { timeLabel } from './format';
  import type { LibraryEntry } from './types';

  interface Props {
    entry: LibraryEntry;
  }

  const { entry }: Props = $props();
</script>

<span class="entry-time">
  {#if entry.kind === 'meeting'}
    <span class="entry-kind" title="Meeting">
      <svg aria-hidden="true" viewBox="0 0 16 16" width="12" height="12">
        <circle cx="5.5" cy="5" r="2.2" fill="none" stroke="currentColor" stroke-width="1.3" />
        <circle cx="11" cy="5.5" r="1.8" fill="none" stroke="currentColor" stroke-width="1.3" />
        <path fill="none" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" d="M1.5 13.5a4 4 0 0 1 8 0M10 9.6a3.3 3.3 0 0 1 4.5 3.4" />
      </svg>
      <span class="visually-hidden">Meeting,</span>
    </span>
  {/if}
  {timeLabel(entry.title)}
</span>
