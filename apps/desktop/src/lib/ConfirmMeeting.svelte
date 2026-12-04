<script lang="ts">
  // Asks once, before the first meeting records (Settings.meetingConsent is
  // false): others are being recorded, so let them know. Cancel has the focus,
  // so Return or Escape records nothing; I understand saves the consent and
  // starts the meeting. The native modal traps focus and makes the window
  // behind it inert; closing it hands the focus back to the button that opened
  // it, when that button is still there.

  import { MEETING_CONSENT } from './format';

  interface Props {
    open: boolean;
    onconfirm: () => void;
    oncancel: () => void;
  }

  const { open, onconfirm, oncancel }: Props = $props();

  let dialog = $state<HTMLDialogElement>();
  let cancelButton = $state<HTMLButtonElement>();
  let opener: HTMLElement | null = null;

  $effect(() => {
    if (open && dialog?.open === false) {
      opener = document.activeElement as HTMLElement | null;
      dialog.showModal();
      cancelButton?.focus();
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

<dialog class="ask" aria-labelledby="consent-title" aria-describedby="consent-text" bind:this={dialog} onclose={closed}>
  <h2 id="consent-title">Record a meeting?</h2>
  <p id="consent-text">{MEETING_CONSENT}</p>
  <div class="confirm-actions">
    <button
      type="button"
      bind:this={cancelButton}
      onclick={() => {
        dialog?.close();
      }}
    >
      Cancel
    </button>
    <button type="button" class="primary" onclick={onconfirm}>I understand</button>
  </div>
</dialog>
