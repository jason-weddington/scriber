<script lang="ts">
  // Asks before an unsaved edit of a saved transcript is thrown away (another
  // recording chosen, or New). Keep editing has the focus, so Return or Escape
  // keeps the edit; Discard drops it and goes on. The native modal traps focus
  // and makes the window behind it inert; closing it hands the focus back to
  // what had it, when that is still there.

  interface Props {
    open: boolean;
    ondiscard: () => void;
    oncancel: () => void;
  }

  const { open, ondiscard, oncancel }: Props = $props();

  let dialog = $state<HTMLDialogElement>();
  let keepButton = $state<HTMLButtonElement>();
  let opener: HTMLElement | null = null;

  $effect(() => {
    if (open && dialog?.open === false) {
      opener = document.activeElement as HTMLElement | null;
      dialog.showModal();
      keepButton?.focus();
    } else if (!open && dialog?.open === true) {
      dialog.close();
    }
  });

  function closed(): void {
    if (opener?.isConnected === true) opener.focus();
    opener = null;
    if (open) oncancel();
  }
</script>

<dialog class="ask" aria-labelledby="discard-title" aria-describedby="discard-text" bind:this={dialog} onclose={closed}>
  <h2 id="discard-title">Discard your edits?</h2>
  <p id="discard-text">Your changes to this transcript are not saved.</p>
  <div class="confirm-actions">
    <button
      type="button"
      bind:this={keepButton}
      onclick={() => {
        dialog?.close();
      }}
    >
      Keep editing
    </button>
    <button type="button" class="danger" onclick={ondiscard}>Discard</button>
  </div>
</dialog>
