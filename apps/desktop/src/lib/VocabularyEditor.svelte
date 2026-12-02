<script lang="ts">
  // The vocabulary editor: one of the two word lists (the glossary file or
  // the learned list) as a modal list, opened from its Settings group. The
  // core reads the files (`openVocabulary` puts both lists in the
  // snapshot's vocabularyView) and makes every change, so a hand-edited
  // glossary keeps its comments and blank lines. A filter narrows the list
  // (ignoring case, over terms and spoken forms); Add term takes a term and,
  // for the glossary, how it is said; each row has a small Remove icon
  // button, and a learned row also "Move to vocabulary". The list scrolls
  // inside a box of fixed height, so filtering never moves the form below
  // it; the one-line status row under the form holds the core's refusal or
  // a disk error. The native modal traps focus over Settings, the filter
  // has the focus when it opens, Escape or Close closes it, and the focus
  // returns to the Manage button that opened it.

  import type { TermList, VocabularyTerm, VocabularyView } from './types';

  interface Props {
    list: TermList | null;
    view: VocabularyView | null;
    busy: boolean;
    error: string | null;
    onadd: (list: TermList, term: string, spoken: string) => Promise<boolean>;
    onremove: (list: TermList, term: string) => void;
    onpromote: (term: string) => void;
    onclose: () => void;
  }

  const { list, view, busy, error, onadd, onremove, onpromote, onclose }: Props = $props();

  let dialog = $state<HTMLDialogElement>();
  let filterField = $state<HTMLInputElement>();
  let termField = $state<HTMLInputElement>();
  let opener: HTMLElement | null = null;
  let filter = $state('');
  let term = $state('');
  let spoken = $state('');
  // The list shown since the last open; kept while the dialog closes.
  let current = $state<TermList>('vocabulary');

  const learned = $derived(current === 'learned');
  const terms = $derived<VocabularyTerm[]>(learned ? (view?.learned ?? []).map((t) => ({ term: t, spoken: null })) : (view?.vocabulary ?? []));
  const needle = $derived(filter.trim().toLowerCase());
  const shown = $derived(terms.filter((t) => matches(t, needle)));

  /** Whether `t` contains `needle` in its term or spoken form, ignoring case. */
  function matches(t: VocabularyTerm, wanted: string): boolean {
    return t.term.toLowerCase().includes(wanted) || (t.spoken ?? '').toLowerCase().includes(wanted);
  }

  // Opened when a list is asked for; only the user closes it (Escape or Close).
  $effect(() => {
    if (list !== null && dialog?.open === false) {
      opener = document.activeElement as HTMLElement | null;
      current = list;
      filter = '';
      term = '';
      spoken = '';
      dialog.showModal();
      filterField?.focus();
    }
  });

  function closed(): void {
    if (opener?.isConnected === true) opener.focus();
    opener = null;
    onclose();
  }

  async function submit(e: SubmitEvent): Promise<void> {
    e.preventDefault();
    if (await onadd(current, term, learned ? '' : spoken)) {
      term = '';
      spoken = '';
    }
    termField?.focus();
  }

  function remove(t: string): void {
    filterField?.focus();
    onremove(current, t);
  }

  function promote(t: string): void {
    filterField?.focus();
    onpromote(t);
  }
</script>

<dialog class="vocab" aria-labelledby="vocab-title" bind:this={dialog} onclose={closed}>
  <div class="settings-head">
    <h2 id="vocab-title">{learned ? 'Learned vocabulary' : 'Vocabulary'}</h2>
    <button
      type="button"
      class="icon quiet"
      aria-label="Close"
      onclick={() => {
        dialog?.close();
      }}
    >
      <svg aria-hidden="true" viewBox="0 0 16 16" width="14" height="14">
        <path fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" d="M3 3l10 10M13 3L3 13" />
      </svg>
    </button>
  </div>
  <div class="vocab-body">
    <input class="vocab-filter" type="text" aria-label="Filter terms" placeholder="Filter" autocomplete="off" spellcheck="false" bind:this={filterField} bind:value={filter} />
    <div class="vocab-list">
      {#if shown.length === 0}
        <p class="vocab-empty">{terms.length === 0 ? 'No terms yet.' : `No terms match “${filter.trim()}”.`}</p>
      {:else}
        <ul aria-label={learned ? 'Learned terms' : 'Terms'}>
          {#each shown as t, i (`${t.term}\u0000${String(i)}`)}
            <li>
              <span class="vocab-term" title={t.term}>{t.term}</span>
              {#if t.spoken !== null}
                <span class="vocab-spoken" title={`Spoken as “${t.spoken}”`}>said “{t.spoken}”</span>
              {/if}
              {#if learned}
                <button
                  type="button"
                  class="quiet vocab-promote"
                  aria-label={`Move to vocabulary: ${t.term}`}
                  disabled={busy}
                  onclick={() => {
                    promote(t.term);
                  }}
                >
                  Move to vocabulary
                </button>
              {/if}
              <button
                type="button"
                class="icon quiet vocab-remove"
                aria-label={`Remove ${t.term}`}
                title="Remove"
                disabled={busy}
                onclick={() => {
                  remove(t.term);
                }}
              >
                <svg aria-hidden="true" viewBox="0 0 16 16" width="10" height="10">
                  <path fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" d="M3 3l10 10M13 3L3 13" />
                </svg>
              </button>
            </li>
          {/each}
        </ul>
      {/if}
    </div>
    <form class="vocab-add" onsubmit={submit}>
      <input type="text" aria-label="New term" placeholder="Term" autocomplete="off" spellcheck="false" bind:this={termField} bind:value={term} />
      {#if !learned}
        <input type="text" aria-label="Spoken as (optional)" placeholder="Spoken as (optional)" autocomplete="off" spellcheck="false" bind:value={spoken} />
      {/if}
      <button type="submit" disabled={busy}>Add term</button>
    </form>
    <div class="status-row">
      {#if error !== null}
        <p class="error" role="alert" title={error}>{error}</p>
      {/if}
    </div>
  </div>
</dialog>
