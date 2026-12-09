<script lang="ts">
  import { icons, type IconName } from './icons';
  const { name, size = 14 }: { name: IconName; size?: number } = $props();
  const glyph = $derived(icons[name]);
</script>

<svg data-icon={name} viewBox={glyph.viewBox} width={size} height={size} fill="currentColor" aria-hidden="true" focusable="false"><path d={glyph.path} /></svg>
