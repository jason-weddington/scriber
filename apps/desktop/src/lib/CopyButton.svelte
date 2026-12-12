<script lang="ts">
  // Quiet icon button: two sheets of paper, a check for 2 s after a successful copy.
  import Icon from './Icon.svelte';

  const {
    disabled = false,
    copy,
  }: {
    disabled?: boolean;
    copy: () => Promise<boolean>;
  } = $props();

  const COPIED_MS = 2000;
  let copied = $state(false);
  let timer: ReturnType<typeof setTimeout> | undefined;
  let clicks = 0;

  $effect(() => () => {
    clicks++;
    clearTimeout(timer);
  });

  async function click(): Promise<void> {
    const mine = ++clicks;
    clearTimeout(timer);
    copied = false;
    const ok = await copy();
    if (!ok || mine !== clicks) return;
    copied = true;
    timer = setTimeout(() => {
      copied = false;
    }, COPIED_MS);
  }
</script>

<button type="button" class="copy" class:copied aria-label="Copy" title="Copy" {disabled} onclick={click}>
  {#if copied}
    <Icon name="check" />
  {:else}
    <Icon name="copy" />
  {/if}
</button>
