<script lang="ts">
  // The recording library: past dictations, newest first, grouped by day.
  // Each row leads with its summary (up to two lines) and the local time
  // beneath it (a meeting's time follows a small two-person glyph, named
  // "Meeting" for assistive tech). Selecting one shows it in the main pane; the small trash
  // button at its top right (shown on hover, focus or selection) asks to move
  // it to the Trash. The search field at the top lists only the entries whose
  // summary or transcript holds what is typed (the core matches it; Escape
  // clears it), still grouped by day. The Select toggle beside it turns
  // each row into a checkbox, with a bar at the bottom saying how many are
  // checked, Move to Trash for them (the window asks first) and Cancel;
  // Escape leaves it too, unless a dialog or the search field takes it. The drawer's right
  // edge is a handle: drag it, or use the arrow keys, to resize.
  import {
    clampLibraryWidth,
    groupByDay,
    LIBRARY_WIDTH_MAX,
    LIBRARY_WIDTH_MIN,
    LIBRARY_WIDTH_STEP,
    rowSummary,
  } from './format';
  import { tick as nextTick } from 'svelte';

  import EntryTime from './EntryTime.svelte';
  import TrashIcon from './TrashIcon.svelte';
  import type { LibraryEntry } from './types';

  interface Props {
    /** Every entry, newest first. */
    entries: LibraryEntry[];
    /** The entries matching the search, or null while it is blank. */
    matches: LibraryEntry[] | null;
    /** What the search field holds. */
    query: string;
    /** The search field changed. */
    onsearch: (query: string) => void;
    open: boolean;
    selected: string | null;
    error: string | null;
    width: number;
    onselect: (entry: LibraryEntry) => void;
    /** The entry whose trash button was pressed (the window asks first). */
    ondelete: (entry: LibraryEntry) => void;
    /** Whether a move to the Trash is in flight (every trash button waits). */
    deleting: boolean;
    /** Whether each row is a checkbox, to move several to the Trash at once. */
    selecting: boolean;
    /** The ids checked while selecting. */
    checked: string[];
    /** The Select toggle, or Cancel: selecting starts or ends. */
    onselecting: (on: boolean) => void;
    /** Row `id`'s checkbox changed to `on`. */
    oncheck: (id: string, on: boolean) => void;
    /** The bar's Move to Trash, for the checked rows (the window asks first). */
    ondeletechecked: () => void;
    /** The width changed (live, not saved). */
    onresize: (width: number) => void;
    /** A drag or key press ended with a new width (save it). */
    onresizeend: () => void;
  }

  const {
    entries,
    matches,
    query,
    onsearch,
    open,
    selected,
    error,
    width,
    onselect,
    ondelete,
    deleting,
    selecting,
    checked,
    onselecting,
    oncheck,
    ondeletechecked,
    onresize,
    onresizeend,
  }: Props = $props();

  const shown = $derived(matches ?? entries);

  // Leaving selection mode (Cancel, Escape or a finished delete) hands the
  // focus to the Select toggle, since the control that had it is gone.
  let toggle = $state<HTMLButtonElement>();
  let wasSelecting = false;
  $effect(() => {
    if (wasSelecting && !selecting) void nextTick().then(() => toggle?.focus());
    wasSelecting = selecting;
  });

  /** Escape leaves selection mode, unless a dialog or the search field (clearing itself) has it. */
  function windowKeydown(e: KeyboardEvent): void {
    if (!selecting || e.key !== 'Escape' || e.defaultPrevented || document.querySelector('dialog[open]') !== null) return;
    e.preventDefault();
    onselecting(false);
  }

  function searchInput(e: Event & { currentTarget: HTMLInputElement }): void {
    onsearch(e.currentTarget.value);
  }

  function searchKeydown(e: KeyboardEvent): void {
    if (e.key !== 'Escape' || query === '') return;
    e.preventDefault();
    onsearch('');
  }

  // The day groups relabel when the clock passes midnight: `tick` moves every
  // minute, and any change to `entries` re-reads the clock too.
  let tick = $state(0);
  const groups = $derived.by(() => {
    // Reading `tick` makes the clock re-read each minute (it is never negative).
    return groupByDay(shown, new Date(Date.now() + Math.min(0, tick)));
  });

  $effect(() => {
    const timer = setInterval(() => {
      tick += 1;
    }, 60_000);
    return () => { clearInterval(timer); };
  });

  let nav = $state<HTMLElement>();
  let dragging = $state(false);
  let pressFocused = false;
  let startX = 0;
  let startWidth = 0;
  let startValue = 0;
  let keyStartValue: number | null = null;

  function onpointerdown(e: PointerEvent): void {
    if (e.button !== 0) return;
    e.preventDefault();
    document.documentElement.classList.add('library-resizing');
    pressFocused = document.activeElement === e.currentTarget;
    startX = e.clientX;
    startWidth = (nav as HTMLElement).getBoundingClientRect().width;
    startValue = width;
    dragging = true;
    (e.currentTarget as HTMLElement).setPointerCapture(e.pointerId);
  }

  function onpointermove(e: PointerEvent): void {
    if (!dragging) return;
    onresize(clampLibraryWidth(startWidth + e.clientX - startX));
  }

  function onlostpointercapture(e: PointerEvent): void {
    document.documentElement.classList.remove('library-resizing');
    if (!pressFocused && document.activeElement === e.currentTarget) (e.currentTarget as HTMLElement).blur();
    dragging = false;
    if (width !== startValue) onresizeend();
  }

  function onkeydown(e: KeyboardEvent): void {
    const rendered = Math.round((nav as HTMLElement).getBoundingClientRect().width);
    let next: number;
    if (e.key === 'ArrowRight') next = rendered + LIBRARY_WIDTH_STEP;
    else if (e.key === 'ArrowLeft') next = rendered - LIBRARY_WIDTH_STEP;
    else if (e.key === 'Home') next = LIBRARY_WIDTH_MIN;
    else if (e.key === 'End') next = LIBRARY_WIDTH_MAX;
    else return;
    e.preventDefault();
    keyStartValue ??= width;
    const clamped = clampLibraryWidth(next);
    if (clamped !== width) onresize(clamped);
  }

  function finishKeys(): void {
    if (keyStartValue === null) return;
    const before = keyStartValue;
    keyStartValue = null;
    if (width !== before) onresizeend();
  }

  function onkeyup(e: KeyboardEvent): void {
    if (['ArrowRight', 'ArrowLeft', 'Home', 'End'].includes(e.key)) finishKeys();
  }
</script>

<svelte:window onkeydown={windowKeydown} />

<nav id="library" class="library" aria-label="Recordings" hidden={!open} style:width="{width}px" bind:this={nav}>
  <div class="library-search">
    <input
      type="search"
      aria-label="Search recordings"
      placeholder="Search recordings"
      autocomplete="off"
      spellcheck="false"
      value={query}
      oninput={searchInput}
      onkeydown={searchKeydown}
    />
    <button
      type="button"
      class="icon quiet select-toggle"
      bind:this={toggle}
      aria-label="Select recordings"
      title="Select"
      aria-pressed={selecting}
      disabled={entries.length === 0 && !selecting}
      onclick={() => {
        onselecting(!selecting);
      }}
    >
      <svg aria-hidden="true" viewBox="0 0 16 16" width="16" height="16">
        <rect x="2" y="2" width="12" height="12" rx="2.5" fill="none" stroke="currentColor" stroke-width="1.3" />
        <path fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" d="M5 8.2l2 2 4-4.4" />
      </svg>
    </button>
  </div>
  {#if error === null && entries.length === 0}
    <p class="empty">No recordings yet.</p>
  {/if}
  <div class="library-scroll">
    {#if error === null && entries.length > 0 && shown.length === 0}
      <p class="empty">No recordings match.</p>
    {/if}
    {#each groups as group, i (group.label)}
      <p class="day" id="library-day-{i}">{group.label}</p>
      <ul aria-labelledby="library-day-{i}">
        {#each group.entries as entry (entry.id)}
          {#if selecting}
            <li class="checkable">
              <label>
                <input
                  type="checkbox"
                  checked={checked.includes(entry.id)}
                  onchange={() => {
                    oncheck(entry.id, !checked.includes(entry.id));
                  }}
                />
                <span class="entry-text">
                  <span class="entry-summary">{rowSummary(entry.summary)}</span>
                  <EntryTime {entry} />
                </span>
              </label>
            </li>
          {:else}
          <li>
            <button
              type="button"
              aria-current={selected === entry.id ? 'true' : undefined}
              onclick={() => {
                onselect(entry);
              }}
            >
              <span class="entry-summary">{rowSummary(entry.summary)}</span>
              <EntryTime {entry} />
            </button>
            <button
              type="button"
              class="icon quiet row-delete"
              aria-label="Move to Trash"
              title="Move to Trash"
              disabled={deleting}
              onclick={() => {
                ondelete(entry);
              }}
            >
              <TrashIcon />
            </button>
          </li>
          {/if}
        {/each}
      </ul>
    {/each}
  </div>
  {#if selecting}
    <div class="select-bar" role="group" aria-label="Selected recordings">
      <span class="select-count" aria-live="polite">{checked.length} selected</span>
      <button type="button" class="danger" disabled={checked.length === 0 || deleting} onclick={ondeletechecked}>Move to Trash</button>
      <button
        type="button"
        onclick={() => {
          onselecting(false);
        }}
      >
        Cancel
      </button>
    </div>
  {/if}
  {#if error !== null}
    <p class="error" role="alert">Could not read the library: {error}</p>
  {/if}
  <!-- A focusable separator is a widget in WAI-ARIA (a window splitter), which
       Svelte's role table does not know, so it flags the tabindex and the
       handlers. -->
  <!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions -->
  <div
    class="library-handle"
    class:dragging
    role="separator"
    tabindex="0"
    aria-orientation="vertical"
    aria-label="Resize library"
    aria-valuenow={width}
    aria-valuemin={LIBRARY_WIDTH_MIN}
    aria-valuemax={LIBRARY_WIDTH_MAX}
    {onpointerdown}
    {onpointermove}
    {onlostpointercapture}
    {onkeydown}
    {onkeyup}
    onblur={finishKeys}
  ></div>
</nav>
