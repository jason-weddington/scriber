#!/usr/bin/env bash
# Download Scriber's default Whisper speech model (Q8_0 GGUF, about 886 MB)
# into the app's data folder, where the app looks for it. The app downloads it
# itself at launch when it is missing; this is the terminal route. Idempotent:
# a model already in place is left alone, and any existing legacy .bin file is
# never deleted. Never run by the gate.
#
#   scripts/fetch-model.sh            into the installed app's data folder
#   SCRIBER_DATA_DIR=/x scripts/fetch-model.sh   somewhere else (tests, smoke checks)
set -euo pipefail
cd "$(dirname "$0")/.."

url=https://huggingface.co/handy-computer/whisper-large-v3-turbo-gguf/resolve/main/whisper-large-v3-turbo-Q8_0.gguf
# Pinned like the app's catalog (crates/scriber-core/src/speech.rs): the exact
# size and SHA-256. A model already in place is checked by size and SHA-256.
bytes=886381728
sha256=257aa7ec9121c22c167d5e2c49e3e76b4ba0e6e27ebc13074eba0a80f8190220

identifier=$(node -p "require('./apps/desktop/src-tauri/tauri.conf.json').identifier")
data=${SCRIBER_DATA_DIR:-"$HOME/Library/Application Support/$identifier"}
model="$data/models/whisper-large-v3-turbo-Q8_0.gguf"

size_of() { stat -f %z "$1" 2>/dev/null || stat -c %s "$1" 2>/dev/null || echo 0; }
hash_of() {
  if command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | cut -d' ' -f1
  else
    sha256sum "$1" | cut -d' ' -f1
  fi
}

if [ -f "$model" ] && [ "$(size_of "$model")" -eq "$bytes" ] && [ "$(hash_of "$model")" = "$sha256" ]; then
  echo "model already present: $model"
  exit 0
fi

mkdir -p "$(dirname "$model")"
partial="$model.part"
echo "downloading $url"
echo "        to $model"
# -C - resumes an interrupted download of the .part file.
curl -fL --retry 3 -C - -o "$partial" "$url"
size=$(size_of "$partial")
if [ "$size" -ne "$bytes" ]; then
  echo "error: the download is $size bytes; expected $bytes" >&2
  rm -f "$partial"
  exit 1
fi
got=$(hash_of "$partial")
if [ "$got" != "$sha256" ]; then
  echo "error: the download's SHA-256 is $got; expected $sha256" >&2
  rm -f "$partial"
  exit 1
fi
mv "$partial" "$model"
echo "model ready: $model ($size bytes)"
