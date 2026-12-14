<script lang="ts">
  // Scriber's styled Settings drop-down, replacing the native <select>. A
  // field-like button with a chevron opens a fixed in-page listbox styled like
  // the microphone menu. Lists longer than SEARCH_AFTER get a search input
  // above the scrolling listbox. Arrow keys, Home/End, Return, Escape and Tab
  // follow standard listbox interaction.
  import { tick } from 'svelte';

  interface Props {
    id: string;
    /** The visible label's text, for the listbox's accessible name. */
    label: string;
    value: string;
    options: [string, string][];
    disabled?: boolean;
    /** Shown, muted, when value is '' (nothing chosen yet). */
    placeholder?: string;
    onchange: (value: string) => void;
  }

  const { id, label, value, options, disabled = false, placeholder = '', onchange }: Props = $props();

  const SEARCH_AFTER = 8;
  let open = $state(false);
  let trigger = $state<HTMLButtonElement>();
  let search = $state<HTMLInputElement>();
  let list = $state<HTMLUListElement>();
  let query = $state('');
  let active = $state(0);
  let top = $state<string | null>(null);
  let bottom = $state<string | null>(null);
  let left = $state('0px');
  let width = $state('0px');
  let maxHeight = $state('240px');

  const searchable = $derived(options.length > SEARCH_AFTER);
  const shown = $derived(options.filter(([, text]) => text.toLowerCase().includes(query.trim().toLowerCase())));
  const current = $derived(options.find(([v]) => v === value)?.[1] ?? value);
  const listboxId = $derived(`${id}-listbox`);
  const activeId = $derived(shown[active] !== undefined ? `${id}-opt-${String(active)}` : undefined);

  $effect(() => {
    if (disabled) open = false;
  });

  /** Closes the popover without moving focus (e.g. when the enclosing dialog closes). */
  export function dismiss(): void {
    open = false;
  }

  async function show(): Promise<void> {
    if (open || disabled || trigger === undefined) return;
    const r = trigger.getBoundingClientRect();
    const above = r.top - 12;
    const below = innerHeight - r.bottom - 12;
    const up = below < 180 && above > below;
    top = up ? null : `${String(r.bottom + 4)}px`;
    bottom = up ? `${String(innerHeight - r.top + 4)}px` : null;
    left = `${String(r.left)}px`;
    width = `${String(r.width)}px`;
    maxHeight = `${String(Math.min(280, up ? above : below))}px`;
    query = '';
    active = Math.max(0, options.findIndex(([v]) => v === value));
    open = true;
    await tick();
    (searchable ? search : list)?.focus();
    list?.children.item(active)?.scrollIntoView({ block: 'nearest' });
  }

  function close(refocus = true): void {
    open = false;
    if (refocus) trigger?.focus();
  }

  function choose(v: string): void {
    close();
    if (v !== value) onchange(v);
  }

  function setActive(index: number): void {
    active = index;
    list?.children.item(index)?.scrollIntoView({ block: 'nearest' });
  }

  function keys(e: KeyboardEvent): void {
    if (e.key === 'Escape') {
      e.preventDefault();
      e.stopPropagation();
      close();
      return;
    }
    if (e.key === 'Tab') {
      if (list !== undefined) list.tabIndex = -1;
      close(false);
      return;
    }
    if (shown.length === 0) {
      if (e.key === 'ArrowDown' || e.key === 'ArrowUp' || e.key === 'Home' || e.key === 'End' || e.key === 'Enter') {
        e.preventDefault();
      }
      return;
    }
    if (e.key === 'ArrowDown') {
      e.preventDefault();
      setActive(Math.min(shown.length - 1, active + 1));
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      setActive(Math.max(0, active - 1));
    } else if (e.key === 'Home') {
      e.preventDefault();
      setActive(0);
    } else if (e.key === 'End') {
      e.preventDefault();
      setActive(shown.length - 1);
    } else if (e.key === 'Enter') {
      e.preventDefault();
      const pick = shown[active];
      if (pick !== undefined) choose(pick[0]);
    }
  }
</script>

<svelte:window
  onresize={() => {
    if (open) close(false);
  }}
/>

<button
  bind:this={trigger}
  {id}
  type="button"
  class="dropdown"
  aria-haspopup="listbox"
  aria-expanded={open}
  aria-controls={open ? listboxId : undefined}
  title={current || undefined}
  {disabled}
  onclick={() => {
    void show();
  }}
  onkeydown={(e) => {
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault();
      void show();
    }
  }}
>
  <span class="dropdown-value" class:placeholder={value === ''}>{value === '' ? placeholder : current}</span>
  <svg class="chevron" viewBox="0 0 12 12" aria-hidden="true">
    <path
      d="M2.5 4.5 6 8l3.5-3.5"
      fill="none"
      stroke="currentColor"
      stroke-width="1.5"
      stroke-linecap="round"
      stroke-linejoin="round"
    />
  </svg>
</button>

{#if open}
  <!-- svelte-ignore a11y_no_static_element_interactions -->
  <div
    class="dropdown-scrim"
    onpointerdown={() => {
      close(false);
    }}
  ></div>
  <div
    class="dropdown-popover"
    style:top
    style:bottom
    style:left
    style:width
    style:max-height={maxHeight}
    onkeydown={keys}
    role="presentation"
  >
    {#if searchable}
      <input
        bind:this={search}
        class="dropdown-search"
        type="search"
        placeholder="Search models"
        aria-label="Search models"
        aria-controls={listboxId}
        bind:value={query}
        oninput={() => {
          active = 0;
        }}
      />
    {/if}
    <ul
      bind:this={list}
      id={listboxId}
      role="listbox"
      aria-label={label}
      tabindex="0"
      aria-activedescendant={activeId}
    >
      {#each shown as [v, text], i (v)}
        <!-- svelte-ignore a11y_click_events_have_key_events -->
        <li
          id={`${id}-opt-${String(i)}`}
          role="option"
          aria-selected={v === value}
          class:active={i === active}
          title={text}
          onpointerenter={() => {
            active = i;
          }}
          onclick={() => {
            choose(v);
          }}
        >
          <span class="check" aria-hidden="true">{v === value ? '✓' : ''}</span><span class="dropdown-text">{text}</span>
        </li>
      {/each}
    </ul>
    {#if shown.length === 0}
      <p class="none">No models match.</p>
    {/if}
  </div>
{/if}
