# Reset to defaults

Approved mock: [index.html](index.html) (art_01a29b1a-6712-779f-83df-1c40ffe274a5, revision 1). Desktop app only.

## Strings

- Button: “Reset to defaults”. For 2 seconds after a reset: a check and “Reset”.
- Title: “Reset settings to defaults?”
- Body: “Every setting goes back to its default, including the shortcuts, speech model and file locations. Recordings, vocabulary files and downloaded models aren’t deleted.”
- Buttons: “Cancel” and “Reset”.
- Errors, both existing: “Could not save the settings: ‹reason›.” and “The speech model is busy.”

## Behaviour

- **Button.** A quiet button in the About row, left of Notices, which doesn’t move. Not shown in the web version.
- **Confirmation.** A modal dialog over Settings. Cancel has the focus, and Escape cancels. Reset uses `--error` for its border and text.
- **Saving.** Both buttons are disabled in place, Reset is `aria-busy`, and Escape does nothing.
- **Refused.** The dialog stays open with the reason above the buttons (`role="alert"`). No setting has changed, shortcuts included. Reset tries again.
- **Done.** The dialog closes, focus returns to the button, and the button shows its check in `--success`. Settings shows the defaults at once. A shortcut being captured stops capturing when the confirmation opens.
- **What resets.** Every setting shown in Settings, in one save: speech model, speech model folder, both vocabulary file locations, pause split, both shortcuts (⌥⌘D and ⌥⌘P), automatic paste, sound, the copied notification once it exists, both Local AI switches and their models, and the daily update check.
- **What is kept.** The microphone, the library drawer’s width and whether it is open, and the hidden `keep_segments`. No file is deleted.
- **Busy.** A reset that would change the speech model while it is in use is refused, as in `set_settings`.
- **Models in a chosen folder.** After a reset Scriber looks in its default folder. A missing default model shows on its card as it does today.

## Layout

- The dialog reserves two lines for the error.
- The button keeps its “Reset to defaults” width while the check shows.
- The buttons in the About row never wrap. A long version is cut with an ellipsis, with the full text as its tooltip.
- Check that the dialog has the same box when it opens, while saving and when refused, and that the version, the button and Notices keep theirs before, during and after a reset.

## Unchanged

Everything else in Settings. There is no per-shortcut reset.
