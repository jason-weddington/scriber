<script lang="ts">
  import { onMount } from 'svelte';
  import { onUpdaterChanged, updaterAct, updaterState } from './bridge';
  import type { Settings, UpdaterSnapshot } from './types';
  import { lastChecked, presentUpdate } from './updates';

  const { settings, settingsReady, version, onautocheck }: {
    settings: Settings;
    settingsReady: boolean;
    version: string;
    onautocheck: (on: boolean) => void;
  } = $props();

  let snapshot = $state<UpdaterSnapshot | null>(null);
  let pending = $state(false);
  let bridgeError = $state('');
  let openNotesFor = $state<string | null>(null);
  let closed = false;
  let eventCount = 0;
  const isClosed = () => closed;
  const presentation = $derived(snapshot && presentUpdate(snapshot));
  const status = $derived(snapshot?.status);
  const config = $derived(status && status.status !== 'unconfigured' ? status.config : undefined);
  const notesKey = $derived(presentation?.notes.length && snapshot?.offer ? snapshot.offer.build : null);
  const notesOpen = $derived(notesKey !== null && openNotesFor === notesKey);
  const error = $derived(bridgeError !== '' || presentation?.error === true);

  onMount(() => {
    let unlisten: (() => void) | undefined;
    void (async () => {
      try {
        unlisten = await onUpdaterChanged((next) => {
          if (closed) return;
          eventCount += 1;
          snapshot = next;
          bridgeError = '';
        });
        if (isClosed()) {
          unlisten();
          return;
        }
        const eventsBeforeRead = eventCount;
        const initial = await updaterState();
        if (!isClosed() && eventCount === eventsBeforeRead) snapshot = initial;
      } catch {
        if (!closed && snapshot === null) bridgeError = 'Couldn’t read update status. Reopen Settings to try again.';
      }
    })();
    return () => {
      closed = true;
      unlisten?.();
    };
  });

  $effect(() => {
    if (notesKey !== openNotesFor) openNotesFor = null;
  });

  async function act(): Promise<void> {
    const command = presentation?.action.command;
    if (!command || pending) return;
    pending = true;
    bridgeError = '';
    const eventsBeforeAction = eventCount;
    try {
      const next = await updaterAct(command);
      if (!closed && eventCount === eventsBeforeAction) snapshot = next;
    } catch {
      if (!closed && eventCount === eventsBeforeAction) bridgeError = 'Couldn’t start the update action. Try again.';
    } finally {
      if (!closed) pending = false;
    }
  }
</script>

<h3 class="section">Updates</h3>
<dl class="update-facts">
  <div><dt>Installed</dt><dd>{config ? `${config.installedVersion} (build ${config.installedBuild})` : version || '—'}</dd></div>
  <div><dt>Channel</dt><dd>{config ? (config.channel === 'stable' ? 'Stable' : 'Preview') : 'None'}</dd></div>
  <div><dt>Last checked</dt><dd>{lastChecked(status && status.status !== 'unconfigured' ? status.lastSuccessfulCheck : null)}</dd></div>
</dl>
<p class="update-status" class:error role={error ? 'alert' : 'status'}>{bridgeError || presentation?.message || ''}</p>
<label class="switch">
  <input type="checkbox" role="switch" checked={!!config && settings.autoCheckUpdates} disabled={!config || !settingsReady}
    onchange={(event) => { onautocheck(event.currentTarget.checked); }} />
  Check for updates automatically every day
</label>
<div class="update-actions">
  <button type="button" class="update-action" class:primary={presentation?.action.primary}
    disabled={pending || (presentation?.action.disabled ?? true)} aria-busy={pending || presentation?.action.busy || undefined}
    onclick={() => { void act(); }}>{presentation?.action.label ?? 'Check for updates now'}</button>
  <button type="button" class="quiet" class:slot-hidden={notesKey === null} aria-hidden={notesKey === null || undefined}
    tabindex={notesKey === null ? -1 : undefined} disabled={notesKey === null} aria-expanded={notesOpen}
    aria-controls={notesOpen ? 'update-notes' : undefined}
    onclick={() => { openNotesFor = notesOpen ? null : notesKey; }}>Release notes</button>
  {#if notesOpen && presentation}
    <!-- svelte-ignore a11y_no_noninteractive_tabindex (The scrollable notes must be keyboard reachable.) -->
    <div id="update-notes" class="update-notes" role="region" tabindex="0" aria-label={`Release notes for Scriber ${snapshot?.offer?.version}`}>
      <ul>{#each presentation.notes as note, index (index)}<li>{note}</li>{/each}</ul>
    </div>
  {/if}
</div>
