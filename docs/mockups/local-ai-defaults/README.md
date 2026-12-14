# Settings › Local AI: no default model, greyed when Ollama is unavailable

The owner approved this at revision 2. `index.html` is the review page. `images/` has today and proposed captures (`today-<state>-<device>-<scheme>.png`, `proposed-<state>-<device>-<scheme>.png`) for desktop and iPhone, in light and dark. The states are:

- `down`: Ollama unavailable.
- `unset`: no model chosen.
- `chosen-open`: a model chosen, with the list open.
- `none`: no models installed. It's proposal only, because today's mock can't produce an empty list.

The reference implementation is the branch `design/local-ai-defaults` (one commit, not for landing). Its `?noModels=1` mock knob exists only for the captures. Everything not named here stays as it is, including the drop-down component from `settings-dropdowns`.

## No default model

Scriber no longer picks a model. The built-in default (`qwen3.8:27b-mlx`) is removed, and an unset cleanup or summary model stays unset (`""`) instead of silently becoming that default. While a job's model is unset, Scriber sends Ollama nothing for that job.

## Ollama unavailable (not installed or not running)

- These four controls are disabled: the cleanup and summary switches, and their two model drop-downs.
- Their labels grey with them, using the shared disabled opacity of 0.45. A switch fades as a whole, through `.switch:has(input:disabled)`. A drop-down's label fades through `label:has(+ button.dropdown:disabled)`.
- The status note keeps its existing one-line slot and reads "Local AI needs Ollama. Install or start Ollama, then reopen Settings." It replaces "Start Ollama, then reopen Settings."

## The drop-down's placeholder

- `Dropdown.svelte` gains an optional `placeholder` prop, shown in `--muted` on `.dropdown-value` while the value is `""`.
- **Ollama lists models, none chosen:** the drop-down is enabled and its placeholder is "Choose a model…".
- **Ollama answers an empty list:** the drop-down is disabled, with the placeholder "No models installed". The switches stay usable.
- **A saved model:** the drop-down shows it as today, with ✓ in the list. A saved model that isn't installed still reads "<model> (not installed)".

## Strings

New: "Choose a model…" and "No models installed". Changed: the Ollama note, as above. No other string changes.

## Checks

- With Ollama down, all four controls are disabled at 0.45 opacity, and nothing in the panel moves compared with Ollama up.
- With nothing saved, both drop-downs show "Choose a model…", and running cleanup or a summary makes no Ollama request.
- With an empty model list, both drop-downs are disabled and show "No models installed".
- Nothing reads or writes `qwen3.8:27b-mlx` as a fallback any more.
