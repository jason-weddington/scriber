<script lang="ts">
  // The confirmation behind Settings' Reset to defaults button: the save in flight and why it was refused.
  interface Props {
    /** The web version has no Reset to defaults, so no dialog either. */
    web: boolean;
    /** Puts every setting back to its default in one save; resolves to the refusal to show, or null once saved. */
    onreset: () => Promise<string | null>;
    /** The reset was saved and the dialog has closed. */
    ondone: () => void;
    /** The dialog closed, however it did. */
    onclosed: () => void;
  }

  const { web, onreset, ondone, onclosed }: Props = $props();

  let dialog = $state<HTMLDialogElement>();
  let resetting = $state(false);
  let resetError = $state<string | null>(null);

  export function ask(): void {
    resetError = null;
    dialog?.showModal();
  }

  export function close(): void {
    dialog?.close();
  }

  async function reset(): Promise<void> {
    resetting = true;
    resetError = null;
    const refused = await onreset();
    resetting = false;
    if (refused !== null) {
      resetError = refused;
      return;
    }
    close();
    ondone();
  }

  /** Escape does nothing while saving. The disabled buttons hand focus to the page, so this listens on the window. */
  function holdWhileResetting(e: KeyboardEvent): void {
    if (resetting && e.key === 'Escape') e.preventDefault();
  }
</script>

<svelte:window onkeydowncapture={holdWhileResetting} />

{#if !web}
  <dialog
    class="settings reset-confirm"
    aria-labelledby="reset-title"
    aria-describedby="reset-body"
    bind:this={dialog}
    oncancel={(e) => {
      if (resetting) e.preventDefault();
    }}
    onclose={() => {
      // Mac WebKit does not focus a clicked button, so the dialog cannot restore it itself.
      onclosed();
    }}
  >
    <h2 id="reset-title">Reset settings to defaults?</h2>
    <p id="reset-body">
      Every setting goes back to its default, including the shortcuts, speech model and file locations. Recordings, vocabulary files and downloaded models aren’t deleted.
    </p>
    <div class="reset-error">
      {#if resetError !== null}<p class="error" role="alert">{resetError}</p>{/if}
    </div>
    <div class="reset-actions">
      <!-- svelte-ignore a11y_autofocus -->
      <button type="button" autofocus disabled={resetting} onclick={close}>Cancel</button>
      <button type="button" class="danger" disabled={resetting} aria-busy={resetting} onclick={() => { void reset(); }}>Reset</button>
    </div>
  </dialog>
{/if}

<style>
  .reset-confirm {
    width: min(420px, calc(100vw - 32px));
    padding: 16px;
    gap: 8px;
  }

  .reset-confirm h2 {
    margin: 0;
    font-size: 15px;
  }

  .reset-confirm p {
    margin: 0;
    line-height: 1.45;
  }

  .reset-error {
    min-height: 2lh;
    line-height: 1.45;
  }

  .reset-actions {
    display: flex;
    justify-content: flex-end;
    gap: 8px;
  }

  .danger {
    border-color: var(--error);
    color: var(--error);
  }
</style>
