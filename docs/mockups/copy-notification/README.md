# A switch for the copied notification

Approved mock: [index.html](index.html) (art_01a29b1d-6c07-7453-b7f8-e1047fc7c824, revision 1). Desktop app only.

- **Row.** In Settings › Recording, directly after the sound switch, with the same markup (`label.switch`, `role="switch"`). Label: “Show a notification when the transcript is copied”. No description. Not shown in the web version.
- **Default.** On. A missing or non-boolean saved value means on.
- **Off.** The notification is not shown when the notice is exactly “Copied to the clipboard.”. The transcript is still copied, and the sound follows its own switch.
- **Problems still show.** Every other notice still shows with the switch off, including one that starts the same way and adds a problem, such as “Copied to the clipboard. Could not archive the recording.”. Compare the whole notice, not its start.
- **When it applies.** From the next dictation, with no restart.
- **A failed save.** Handled as for the sound switch, with the reason in the existing status row.
- **Reset to defaults.** Turns this switch back on.
- **Layout.** One line at both window sizes. Check that the row and the sound row keep the same boxes when the switch changes.
- **Unchanged.** Everything else in Settings.
