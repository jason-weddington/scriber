#!/usr/bin/env bash
# Build scriber-mcp (Scriber's Model Context Protocol server, for Claude Code,
# Kiro CLI and other MCP clients) in release mode and copy it to
# ~/.local/bin/scriber-mcp, the path the README's `claude mcp add` and Kiro
# configuration use. It touches no client's configuration. Never run by the gate.
#
#   scripts/install-mcp.sh                  into ~/.local/bin
#   SCRIBER_MCP_BIN=/x scripts/install-mcp.sh   into the folder /x instead
set -euo pipefail
cd "$(dirname "$0")/.."

bin=${SCRIBER_MCP_BIN:-"$HOME/.local/bin"}

cargo build --release --locked -p scriber-mcp
mkdir -p "$bin"
# Copy to a temporary name and rename, so a client starting the server
# meanwhile never runs a half-written binary.
cp target/release/scriber-mcp "$bin/.scriber-mcp.partial"
mv -f "$bin/.scriber-mcp.partial" "$bin/scriber-mcp"
echo "installed: $bin/scriber-mcp"
echo "Claude Code: claude mcp add --scope user scriber -- $bin/scriber-mcp"
