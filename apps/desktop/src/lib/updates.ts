import type { UpdateBlocker, UpdaterAction, UpdaterSnapshot } from './types';

const blockerCopy = {
  activeRecording: 'Can’t update while a recording is in progress. Try again when it ends.',
  pausedSession: 'Can’t update while a recording is paused. Finish or discard it, then try again.',
  transcription: 'Can’t update while a transcript is being processed. Try again when it’s done.',
  speechModelDownload: 'Can’t update while a speech model is downloading. Try again when it’s done.',
  libraryAudioEncode: 'Can’t update while the library is saving. Try again in a moment.',
  libraryTitleSummary: 'Can’t update while the library is saving. Try again in a moment.',
  speechModelLifecycle: 'Can’t update while the speech model is switching. Try again in a moment.',
  flushFailed: 'Couldn’t finish saving your settings and library. Try again.',
} satisfies Record<UpdateBlocker, string>;

export function lastChecked(seconds: number | null, now = Date.now()): string {
  if (seconds === null) return 'Never';
  const minutes = Math.floor((now / 1000 - seconds) / 60);
  if (minutes < 1) return 'Just now';
  const relative = new Intl.RelativeTimeFormat('en', { numeric: 'always' });
  if (minutes < 60) return relative.format(-minutes, 'minute');
  if (minutes < 1440) return relative.format(-Math.floor(minutes / 60), 'hour');
  return relative.format(-Math.floor(minutes / 1440), 'day');
}

function progress(downloaded: number, total: number | null): string {
  const mb = (bytes: number) => (bytes / 1_000_000).toFixed(1);
  return total === null ? `${mb(downloaded)} MB` : `${mb(downloaded)} of ${mb(total)} MB`;
}

const actions = {
  check: { label: 'Check for updates now', primary: false, command: 'check', busy: false, disabled: false },
  unavailable: { label: 'Check for updates now', primary: false, command: null, busy: false, disabled: true },
  checking: { label: 'Checking…', primary: false, command: null, busy: true, disabled: true },
  download: { label: 'Update now', primary: true, command: 'download', busy: false, disabled: false },
  downloading: { label: 'Downloading…', primary: true, command: null, busy: true, disabled: true },
  verifying: { label: 'Verifying…', primary: true, command: null, busy: true, disabled: true },
  install: { label: 'Restart and update', primary: true, command: 'install', busy: false, disabled: false },
  installing: { label: 'Restarting…', primary: true, command: null, busy: true, disabled: true },
} as const satisfies Record<string, { label: string; primary: boolean; command: UpdaterAction | null; busy: boolean; disabled: boolean }>;

export function presentUpdate({ status, offer }: UpdaterSnapshot) {
  const release = offer ? `Scriber ${offer.version}` : 'Scriber';
  const ready = `${release} is ready to install.`;
  const show = (message: string, action: keyof typeof actions, notes = false, error = false) => ({
    message,
    action: actions[action],
    notes: notes ? (offer?.releaseNotes ?? '').split(/\r?\n/).map((line) => line.trim()).filter(Boolean) : [],
    error,
  });

  switch (status.status) {
    case 'unconfigured':
      return show('Updates aren’t set up for this build.', 'unavailable');
    case 'idle':
      return show('', 'check');
    case 'checking':
      return show('Checking for updates…', 'checking');
    case 'upToDate':
      return show('Scriber is up to date.', 'check');
    case 'available':
      return show(`Scriber ${status.version} (build ${status.build}) is available.`, 'download', true);
    case 'downloading':
      return show(`Downloading ${release}… ${progress(status.bytesDownloaded, status.bytesTotal)}`, 'downloading', true);
    case 'verifying':
      return show(`Verifying ${release}…`, 'verifying', true);
    case 'readyToRestart':
      return show(ready, 'install', true);
    case 'installing':
      return show(ready, 'installing', true);
    case 'blocked':
      return show(status.blockers[0] ? blockerCopy[status.blockers[0]] : 'Couldn’t install the update. Try again.', 'install', true, true);
    case 'error':
      switch (status.kind) {
        case 'check':
          return show(
            status.localNetworkHintEligible
              ? 'Couldn’t reach the update server. Allow Scriber in System Settings › Privacy & Security › Local Network.'
              : 'Couldn’t check for updates. Try again.',
            'check', false, true,
          );
        case 'download':
          return show('Couldn’t download the update. Try again.', 'download', true, true);
        case 'verify':
          return show('Couldn’t verify the update. Try again.', 'download', true, true);
        case 'swap':
          return show('Couldn’t install the update. Try again.', 'install', true, true);
        case 'relaunch':
          return show(`Scriber updated to ${offer?.version ?? 'a new version'}, but couldn’t reopen automatically. Quit and open Scriber again, or reinstall it.`, 'check', false, true);
      }
  }
}
