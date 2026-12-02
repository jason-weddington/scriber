<script lang="ts">
  // Asks before a recording (or several) goes to the Trash. Cancel has the focus, so
  // Return or Escape keeps the recording; Move to Trash is the destructive
  // button and is disabled while the move is in flight. The native modal
  // traps focus and makes the window behind it inert; closing it hands the
  // focus back to the button that opened it, when that button is still there.

  import { deleteQuestion } from './format';
  import TrashIcon from './TrashIcon.svelte';
  import type { DeleteTarget } from './types';

  interface Props {
    target: DeleteTarget | null;
    busy: boolean;
    onconfirm: (ids: string[]) => void;
    oncancel: () => void;
  }

  const { target, busy, onconfirm, oncancel }: Props = $props();

  const count = $derived(target?.ids.length ?? 1);
  let dialog = $state<HTMLDialogElement>();
  let cancelButton = $state<HTMLButtonElement>();
  let opener: HTMLElement | null = null;

  $effect(() => {
    if (target !== null && dialog?.open === false) {
      opener = document.activeElement as HTMLElement | null;
      dialog.showModal();
      cancelButton?.focus();
    } else if (target === null && dialog?.open === true) {
      dialog.close();
    }
  });

  function closed(): void {
    if (opener?.isConnected === true) opener.focus();
    opener = null;
    if (target !== null) oncancel();
  }
</script>

<dialog
  class="confirm"
  aria-labelledby="confirm-title"
  aria-describedby="confirm-text"
  bind:this={dialog}
  onclose={closed}
  oncancel={(e) => {
    if (busy) e.preventDefault();
  }}
>
  <h2 id="confirm-title">{deleteQuestion(count)}</h2>
  {#if count === 1}
    <p id="confirm-text">“<span class="confirm-label">{target?.label ?? ''}</span>” goes to the Trash with its transcript and audio, and leaves the library.</p>
  {:else}
    <p id="confirm-text">They go to the Trash with their transcripts and audio, and leave the library.</p>
  {/if}
  <div class="confirm-actions">
    <button
      type="button"
      bind:this={cancelButton}
      disabled={busy}
      onclick={() => {
        dialog?.close();
      }}
    >
      Cancel
    </button>
    <button
      type="button"
      class="danger"
      disabled={busy}
      onclick={() => {
        if (target !== null) onconfirm(target.ids);
      }}
    >
      <TrashIcon size={16} />
      Move to Trash
    </button>
  </div>
</dialog>
