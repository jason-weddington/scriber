<script lang="ts">
  // Inline quiet icon button or primary phone dock action: two sheets of paper,
  // a check for 2 s after a successful copy.
  import Icon from './Icon.svelte';

  const {
    disabled = false,
    variant = 'inline',
    copy,
  }: {
    disabled?: boolean;
    variant?: 'inline' | 'dock';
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

{#if variant === 'dock'}
  <button type="button" class="primary" class:copied {disabled} onclick={click}>
    <Icon name={copied ? 'check' : 'copy'} size={18} />Copy
  </button>
{:else}
  <button type="button" class="copy" class:copied aria-label="Copy" title="Copy" {disabled} onclick={click}>
    {#if copied}
      <Icon name="check" />
    {:else}
      <Icon name="copy" />
    {/if}
  </button>
{/if}
