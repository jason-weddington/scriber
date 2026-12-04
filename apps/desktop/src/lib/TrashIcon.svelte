<script lang="ts">
  // A trash can, for the buttons that move a recording to the Trash: 14 px
  // in the drawer's rows, 16 px on the shown entry and in the confirmation.
  const { size = 14 }: { size?: number } = $props();
</script>

<svg aria-hidden="true" viewBox="0 0 16 16" width={size} height={size}>
  <path
    fill="none"
    stroke="currentColor"
    stroke-width="1.3"
    stroke-linecap="round"
    stroke-linejoin="round"
    d="M2.5 4h11M6 4V2.5h4V4M4 4l.7 9.2a1 1 0 0 0 1 .8h4.6a1 1 0 0 0 1-.8L12 4M6.75 6.5v5M9.25 6.5v5"
  />
</svg>
