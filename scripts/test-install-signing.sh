#!/usr/bin/env bash
# Portable Bash CLI regression suite for scripts/install.sh and scripts/sign-mac.sh.
# Uses a disposable fixture tree, isolated HOME/TMPDIR, real Node for JSON checks,
# and PATH stubs for build, process guard, and Apple commands. Never uses real
# Apple credentials, Apple tools, a GUI, or real /Applications.
set -euo pipefail
unset CDPATH

repo_root=$(cd "$(dirname "$0")/.." && pwd)

REAL_NODE=$(command -v node)
REAL_MV=$(command -v mv)
REAL_RM=$(command -v rm)
REAL_TAR=$(command -v tar)
REAL_CP=$(command -v cp)
REAL_MKDIR=$(command -v mkdir)
REAL_CHMOD=$(command -v chmod)
REAL_DIRNAME=$(command -v dirname)
REAL_BASENAME=$(command -v basename)
REAL_MKTEMP=$(command -v mktemp)
REAL_CAT=$(command -v cat)
REAL_BASH=$(command -v bash)

tmp_base=${TMPDIR:-/tmp}
tmp_base=${tmp_base%/}
work_root=$(mktemp -d "${tmp_base}/scriber-install-test.XXXXXX")
trap 'rm -rf "$work_root" || true' EXIT

pass_count=0
fail_count=0

fail_case() {
  echo "test-install-signing: FAIL: $1" >&2
  if [ $# -ge 2 ]; then
    echo "  detail: $2" >&2
  fi
  fail_count=$((fail_count + 1))
}

pass_case() {
  echo "test-install-signing: ok: $1" >&2
  pass_count=$((pass_count + 1))
}

# Build a clean disposable fixture repository and stub bin directory for one case.
setup_case() {
  local case_id=$1
  CASE_DIR="$work_root/$case_id"
  "$REAL_RM" -rf "$CASE_DIR"
  "$REAL_MKDIR" -p \
    "$CASE_DIR/repo/scripts" \
    "$CASE_DIR/repo/apps/desktop/src-tauri" \
    "$CASE_DIR/home" \
    "$CASE_DIR/tmp" \
    "$CASE_DIR/bin" \
    "$CASE_DIR/fake-apps" \
    "$CASE_DIR/out"

  "$REAL_CP" "$repo_root/scripts/install.sh" "$CASE_DIR/repo/scripts/install.sh"
  "$REAL_CP" "$repo_root/scripts/sign-mac.sh" "$CASE_DIR/repo/scripts/sign-mac.sh"
  "$REAL_CP" "$repo_root/apps/desktop/src-tauri/Entitlements.plist" \
    "$CASE_DIR/repo/apps/desktop/src-tauri/Entitlements.plist"
  "$REAL_CHMOD" +x "$CASE_DIR/repo/scripts/install.sh" "$CASE_DIR/repo/scripts/sign-mac.sh"

  "$REAL_CAT" > "$CASE_DIR/repo/apps/desktop/src-tauri/tauri.conf.json" <<'JSON'
{
  "productName": "Scriber"
}
JSON

  STUB_LOG="$CASE_DIR/calls.log"
  : > "$STUB_LOG"

  # Link minimal real utilities into isolated bin so PATH needs nothing else.
  ln -s "$REAL_NODE" "$CASE_DIR/bin/node"
  ln -s "$REAL_TAR" "$CASE_DIR/bin/tar"
  ln -s "$REAL_CP" "$CASE_DIR/bin/cp"
  ln -s "$REAL_MKDIR" "$CASE_DIR/bin/mkdir"
  ln -s "$REAL_CHMOD" "$CASE_DIR/bin/chmod"
  ln -s "$REAL_DIRNAME" "$CASE_DIR/bin/dirname"
  ln -s "$REAL_BASENAME" "$CASE_DIR/bin/basename"
  ln -s "$REAL_MKTEMP" "$CASE_DIR/bin/mktemp"
  ln -s "$REAL_BASH" "$CASE_DIR/bin/bash"

  # Helper sourced by stubs to log exact argv vectors and reject leaked password env.
  "$REAL_CAT" > "$CASE_DIR/stub-lib.sh" <<'EOF'
#!/usr/bin/env bash
stub_check_no_pw_env() {
  if [ -n "${SCRIBER_SIGN_KEYCHAIN_PASSWORD+x}" ]; then
    echo "STUB_ERROR: SCRIBER_SIGN_KEYCHAIN_PASSWORD leaked into child environment ($1)" >&2
    exit 99
  fi
}
stub_log() {
  local out=""
  local first=1
  local arg=""
  for arg in "$@"; do
    if [ "$first" -eq 0 ]; then
      out="${out}<SEP>"
    fi
    out="${out}${arg}"
    first=0
  done
  printf '%s\n' "$out" >> "$STUB_LOG"
}
EOF

  # Stub: pgrep
  "$REAL_CAT" > "$CASE_DIR/bin/pgrep" <<EOF
#!$REAL_BASH
set -euo pipefail
. "$CASE_DIR/stub-lib.sh"
stub_check_no_pw_env pgrep
stub_log pgrep "\$@"
if [ "\${STUB_PGREP_RUNNING:-0}" = "1" ]; then
  echo "12345"
  exit 0
fi
exit 1
EOF

  # Stub: pnpm
  "$REAL_CAT" > "$CASE_DIR/bin/pnpm" <<EOF
#!$REAL_BASH
set -euo pipefail
. "$CASE_DIR/stub-lib.sh"
stub_check_no_pw_env pnpm
stub_log pnpm "\$@"
if [ "\${1:-}" = "tauri" ] && [ "\${2:-}" = "build" ]; then
  if [ "\${STUB_PNPM_SKIP_BUNDLE:-0}" != "1" ]; then
    "$REAL_MKDIR" -p "target/release/bundle/macos/Scriber.app/Contents/MacOS"
    printf 'fake-binary\n' > "target/release/bundle/macos/Scriber.app/Contents/MacOS/scriber-app"
  fi
fi
exit "\${STUB_PNPM_EXIT:-0}"
EOF

  # Stub: security
  "$REAL_CAT" > "$CASE_DIR/bin/security" <<EOF
#!$REAL_BASH
set -euo pipefail
. "$CASE_DIR/stub-lib.sh"
stub_check_no_pw_env security
stub_log security "\$@"
sub=\${1:-}
case "\$sub" in
  unlock-keychain)
    if [ "\${STUB_SECURITY_UNLOCK_FAIL:-0}" = "1" ]; then
      if [ "\${STUB_SECURITY_UNLOCK_ECHO_PW:-0}" = "1" ] && [ "\${2:-}" = "-p" ]; then
        echo "stdout leaked password: \${3:-}"
        echo "stderr leaked password: \${3:-}" >&2
      fi
      exit 1
    fi
    exit 0
    ;;
  find-identity)
    if [ "\${STUB_SECURITY_FIND_FAIL:-0}" = "1" ]; then
      echo "security: find-identity failed" >&2
      exit 1
    fi
    if [ -n "\${STUB_SECURITY_FIND_OUT_FILE:-}" ]; then
      "$REAL_CAT" "\$STUB_SECURITY_FIND_OUT_FILE"
    else
      printf '  1) 0123456789ABCDEF0123456789ABCDEF01234567 "%s"\n     1 valid identities found\n' \
        "\${STUB_IDENTITY_NAME:-Developer ID Application: Example Corp (ABCDE12345)}"
    fi
    exit 0
    ;;
  *)
    echo "unexpected security subcommand: \$sub" >&2
    exit 98
    ;;
esac
EOF

  # Stub: codesign
  "$REAL_CAT" > "$CASE_DIR/bin/codesign" <<EOF
#!$REAL_BASH
set -euo pipefail
. "$CASE_DIR/stub-lib.sh"
stub_check_no_pw_env codesign
stub_log codesign "\$@"
case "\${1:-}" in
  --sign)
    exit "\${STUB_CODESIGN_SIGN_EXIT:-0}"
    ;;
  --verify)
    last_arg=""
    for a in "\$@"; do last_arg=\$a; done
    case "\$last_arg" in
      *"/scriber-extract."*)
        exit "\${STUB_CODESIGN_VERIFY_EXTRACTED_EXIT:-0}"
        ;;
      *)
        exit "\${STUB_CODESIGN_VERIFY_EXIT:-0}"
        ;;
    esac
    ;;
  --display)
    if [ "\${STUB_CODESIGN_DISPLAY_EXIT:-0}" != "0" ]; then
      exit "\$STUB_CODESIGN_DISPLAY_EXIT"
    fi
    if [ -n "\${STUB_CODESIGN_DISPLAY_FILE:-}" ]; then
      "$REAL_CAT" "\$STUB_CODESIGN_DISPLAY_FILE" >&2
    else
      {
        echo "Executable=apps/desktop/target/release/bundle/macos/Scriber.app/Contents/MacOS/scriber-app"
        echo "Identifier=com.example.scriber"
        echo "Format=app bundle with Mach-O thin (arm64)"
        echo "CodeDirectory v=20500 size=1000 flags=\${STUB_CODESIGN_FLAGS:-0x10000(runtime)} hashes=10+2 location=embedded"
        echo "Authority=\${STUB_CODESIGN_AUTHORITY:-Developer ID Application: Example Corp (ABCDE12345)}"
        echo "Authority=Developer ID Certification Authority"
        echo "Authority=Apple Root CA"
        echo "Timestamp=\${STUB_CODESIGN_TIMESTAMP:-Dec 13, 2026 at 12:00:00 PM}"
        echo "TeamIdentifier=\${STUB_CODESIGN_TEAM_ID:-ABCDE12345}"
      } >&2
    fi
    exit 0
    ;;
  *)
    echo "unexpected codesign invocation: \$*" >&2
    exit 98
    ;;
esac
EOF

  # Stub: xcrun
  "$REAL_CAT" > "$CASE_DIR/bin/xcrun" <<EOF
#!$REAL_BASH
set -euo pipefail
. "$CASE_DIR/stub-lib.sh"
stub_check_no_pw_env xcrun
stub_log xcrun "\$@"
case "\${1:-}" in
  notarytool)
    if [ -n "\${STUB_NOTARY_JSON_FILE:-}" ]; then
      "$REAL_CAT" "\$STUB_NOTARY_JSON_FILE"
    else
      printf '{"id":"sub-001","message":"Successfully received submission info","status":"Accepted"}\n'
    fi
    exit "\${STUB_NOTARY_EXIT:-0}"
    ;;
  stapler)
    case "\${2:-}" in
      staple)
        exit "\${STUB_STAPLER_STAPLE_EXIT:-0}"
        ;;
      validate)
        target_arg=\${3:-}
        case "\$target_arg" in
          *"/scriber-extract."*)
            exit "\${STUB_STAPLER_VALIDATE_EXTRACTED_EXIT:-0}"
            ;;
          *)
            exit "\${STUB_STAPLER_VALIDATE_EXIT:-0}"
            ;;
        esac
        ;;
      *)
        echo "unexpected stapler action: \${2:-}" >&2
        exit 98
        ;;
    esac
    ;;
  *)
    echo "unexpected xcrun tool: \${1:-}" >&2
    exit 98
    ;;
esac
EOF

  # Stub: spctl
  "$REAL_CAT" > "$CASE_DIR/bin/spctl" <<EOF
#!$REAL_BASH
set -euo pipefail
. "$CASE_DIR/stub-lib.sh"
stub_check_no_pw_env spctl
stub_log spctl "\$@"
exit "\${STUB_SPCTL_EXIT:-0}"
EOF

  # Stub: ditto (archives via tar; intercepts /Applications copies into fake-apps)
  "$REAL_CAT" > "$CASE_DIR/bin/ditto" <<EOF
#!$REAL_BASH
set -euo pipefail
. "$CASE_DIR/stub-lib.sh"
stub_check_no_pw_env ditto
stub_log ditto "\$@"
if [ "\${1:-}" = "-c" ] && [ "\${2:-}" = "-k" ] && [ "\${3:-}" = "--keepParent" ]; then
  src=\$4
  dst=\$5
  "$REAL_TAR" -C "\$("$REAL_DIRNAME" "\$src")" -cf "\$dst" "\$("$REAL_BASENAME" "\$src")"
  exit 0
elif [ "\${1:-}" = "-x" ] && [ "\${2:-}" = "-k" ]; then
  src=\$3
  dst=\$4
  if [ "\${STUB_DITTO_EXTRACT_EMPTY:-0}" = "1" ]; then
    exit 0
  fi
  "$REAL_TAR" -C "\$dst" -xf "\$src"
  exit 0
elif [ \$# -eq 2 ]; then
  src=\$1
  dst=\$2
  case "\$dst" in
    /Applications/*)
      mapped="$CASE_DIR/fake-apps/\${dst#/Applications/}"
      "$REAL_MKDIR" -p "\$("$REAL_DIRNAME" "\$mapped")"
      "$REAL_CP" -R "\$src" "\$mapped"
      exit 0
      ;;
    *)
      "$REAL_CP" -R "\$src" "\$dst"
      exit 0
      ;;
  esac
fi
echo "unexpected ditto args: \$*" >&2
exit 98
EOF

  # Stub: mv (intercepts /Applications/* to fake-apps; delegates all other paths)
  "$REAL_CAT" > "$CASE_DIR/bin/mv" <<EOF
#!$REAL_BASH
set -euo pipefail
. "$CASE_DIR/stub-lib.sh"
stub_check_no_pw_env mv
has_apps=0
for a in "\$@"; do
  case "\$a" in
    /Applications/*) has_apps=1 ;;
  esac
done
if [ "\$has_apps" -eq 0 ]; then
  exec "$REAL_MV" "\$@"
fi
stub_log mv "\$@"
mapped_args=()
for a in "\$@"; do
  case "\$a" in
    /Applications/*)
      mapped_args[\${#mapped_args[@]}]="$CASE_DIR/fake-apps/\${a#/Applications/}"
      ;;
    *)
      mapped_args[\${#mapped_args[@]}]=\$a
      ;;
  esac
done
# On a real Mac host where /Applications/Scriber.app exists, install.sh runs
# mv /Applications/Scriber.app /Applications/Scriber.app.old even if fake-apps
# did not have a pre-existing copy; treat that swap cleanly.
if [ "\${#mapped_args[@]}" -eq 2 ] && [ ! -e "\${mapped_args[0]}" ]; then
  case "\${mapped_args[1]}" in
    *.old) exit 0 ;;
  esac
fi
exec "$REAL_MV" "\${mapped_args[@]}"
EOF

  # Stub: rm (intercepts /Applications/* to fake-apps; delegates all other paths)
  "$REAL_CAT" > "$CASE_DIR/bin/rm" <<EOF
#!$REAL_BASH
set -euo pipefail
. "$CASE_DIR/stub-lib.sh"
stub_check_no_pw_env rm
has_apps=0
for a in "\$@"; do
  case "\$a" in
    /Applications/*) has_apps=1 ;;
  esac
done
if [ "\$has_apps" -eq 0 ]; then
  exec "$REAL_RM" "\$@"
fi
stub_log rm "\$@"
mapped_args=()
for a in "\$@"; do
  case "\$a" in
    /Applications/*)
      mapped_args[\${#mapped_args[@]}]="$CASE_DIR/fake-apps/\${a#/Applications/}"
      ;;
    *)
      mapped_args[\${#mapped_args[@]}]=\$a
      ;;
  esac
done
exec "$REAL_RM" "\${mapped_args[@]}"
EOF

  "$REAL_CHMOD" +x \
    "$CASE_DIR/stub-lib.sh" \
    "$CASE_DIR/bin/pgrep" \
    "$CASE_DIR/bin/pnpm" \
    "$CASE_DIR/bin/security" \
    "$CASE_DIR/bin/codesign" \
    "$CASE_DIR/bin/xcrun" \
    "$CASE_DIR/bin/spctl" \
    "$CASE_DIR/bin/ditto" \
    "$CASE_DIR/bin/mv" \
    "$CASE_DIR/bin/rm"
}

# Run scripts/install.sh inside a clean environment for the current case.
# Usage: run_installer [--xtrace] [--env K=V ...] -- [installer args...]
run_installer() {
  local use_xtrace=0
  local env_pairs=()
  while [ $# -gt 0 ]; do
    case "$1" in
      --xtrace)
        use_xtrace=1
        shift
        ;;
      --env)
        env_pairs[${#env_pairs[@]}]=$2
        shift 2
        ;;
      --)
        shift
        break
        ;;
      *)
        echo "internal test bug: unexpected arg to run_installer: $1" >&2
        exit 99
        ;;
    esac
  done

  LAST_OUT="$CASE_DIR/stdout.txt"
  LAST_ERR="$CASE_DIR/stderr.txt"
  : > "$LAST_OUT"
  : > "$LAST_ERR"

  local bash_cmd=("$REAL_BASH")
  if [ "$use_xtrace" -eq 1 ]; then
    bash_cmd=("$REAL_BASH" "-x")
  fi

  local rc=0
  (
    cd "$CASE_DIR/repo"
    env -i \
      HOME="$CASE_DIR/home" \
      TMPDIR="$CASE_DIR/tmp" \
      PATH="$CASE_DIR/bin" \
      STUB_LOG="$STUB_LOG" \
      ${env_pairs[@]+"${env_pairs[@]}"} \
      "${bash_cmd[@]}" scripts/install.sh "$@"
  ) >"$LAST_OUT" 2>"$LAST_ERR" || rc=$?
  LAST_RC=$rc
}

assert_log_empty() {
  local name=$1
  if [ -s "$STUB_LOG" ]; then
    fail_case "$name" "expected no stub invocations, got: $("$REAL_CAT" "$STUB_LOG")"
    return 1
  fi
  return 0
}

assert_log_contains() {
  local name=$1
  local needle=$2
  if ! grep -Fqx -- "$needle" "$STUB_LOG"; then
    fail_case "$name" "missing exact call '$needle' in log: $("$REAL_CAT" "$STUB_LOG")"
    return 1
  fi
  return 0
}

assert_log_not_contains_prefix() {
  local name=$1
  local prefix=$2
  if grep -Fq -- "$prefix" "$STUB_LOG"; then
    fail_case "$name" "unexpected call matching '$prefix' in log: $("$REAL_CAT" "$STUB_LOG")"
    return 1
  fi
  return 0
}

assert_no_scratch_left() {
  local name=$1
  local extra_dir=${2:-}
  local leftover=""
  leftover=$(find "$CASE_DIR/tmp" -mindepth 1 -maxdepth 1 2>/dev/null || true)
  if [ -n "$leftover" ]; then
    fail_case "$name" "leftover temp entries in TMPDIR: $leftover"
    return 1
  fi
  if [ -n "$extra_dir" ]; then
    leftover=$(find "$extra_dir" -mindepth 1 -maxdepth 1 -name '.scriber-archive.*' 2>/dev/null || true)
    if [ -n "$leftover" ]; then
      fail_case "$name" "leftover staging entries in $extra_dir: $leftover"
      return 1
    fi
  fi
  return 0
}

# =============================================================================
# 1. CLI usage errors: exit 2 before building or side effects
# =============================================================================
check_usage_exit2() {
  local id=$1
  shift
  setup_case "usage-$id"
  run_installer -- "$@"
  if [ "$LAST_RC" -ne 2 ]; then
    fail_case "usage $id" "expected exit 2, got $LAST_RC (stderr: $("$REAL_CAT" "$LAST_ERR"))"
  elif assert_log_empty "usage $id"; then
    pass_case "usage $id exits 2 before building"
  fi
}

check_usage_exit2 "unknown-flag" --unknown
check_usage_exit2 "positional" extra-arg
check_usage_exit2 "archive-missing" --archive
check_usage_exit2 "archive-empty" --archive ""
check_usage_exit2 "archive-option-like-long" --archive --notarize
check_usage_exit2 "archive-option-like-short" --archive -x
check_usage_exit2 "archive-eq-empty" --archive=
check_usage_exit2 "archive-eq-option-like" --archive=--build-only

# =============================================================================
# 2. Archive destination rejects directories and symlinks before building
# =============================================================================
setup_case "archive-dir-dest"
"$REAL_MKDIR" -p "$CASE_DIR/out/existing-dir"
run_installer -- --build-only --archive "$CASE_DIR/out/existing-dir"
if [ "$LAST_RC" -eq 0 ]; then
  fail_case "archive rejects directory destination" "expected non-zero exit"
elif assert_log_empty "archive rejects directory destination"; then
  pass_case "archive rejects directory destination before building"
fi

setup_case "archive-symlink-dest"
printf 'real\n' > "$CASE_DIR/out/real.zip"
ln -s "$CASE_DIR/out/real.zip" "$CASE_DIR/out/link.zip"
run_installer -- --build-only --archive "$CASE_DIR/out/link.zip"
if [ "$LAST_RC" -eq 0 ]; then
  fail_case "archive rejects symlink destination" "expected non-zero exit"
elif assert_log_empty "archive rejects symlink destination"; then
  pass_case "archive rejects symlink destination before building"
fi

setup_case "archive-dangling-symlink-dest"
ln -s "$CASE_DIR/out/does-not-exist.zip" "$CASE_DIR/out/dangling.zip"
run_installer -- --build-only --archive "$CASE_DIR/out/dangling.zip"
if [ "$LAST_RC" -eq 0 ]; then
  fail_case "archive rejects dangling symlink destination" "expected non-zero exit"
elif assert_log_empty "archive rejects dangling symlink destination"; then
  pass_case "archive rejects dangling symlink destination before building"
fi

# =============================================================================
# 3. Default install: running-app guard rejects before building
# =============================================================================
setup_case "running-app-guard"
run_installer --env STUB_PGREP_RUNNING=1 --
if [ "$LAST_RC" -eq 0 ]; then
  fail_case "running-app guard" "expected non-zero exit when app is running"
elif assert_log_contains "running-app guard" "pgrep<SEP>-f<SEP>/Applications/Scriber.app/Contents/MacOS/" && \
     assert_log_not_contains_prefix "running-app guard" "pnpm<SEP>" && \
     assert_log_not_contains_prefix "running-app guard" "ditto<SEP>"; then
  pass_case "default install rejects running app before building"
fi

# =============================================================================
# 4. Zero-config default install: ad-hoc verify + staged /Applications install
# =============================================================================
setup_case "default-adhoc-install"
run_installer --
if [ "$LAST_RC" -ne 0 ]; then
  fail_case "default ad-hoc install" "exit $LAST_RC: $("$REAL_CAT" "$LAST_ERR")"
elif assert_log_contains "default ad-hoc install" "pgrep<SEP>-f<SEP>/Applications/Scriber.app/Contents/MacOS/" && \
     assert_log_contains "default ad-hoc install" "pnpm<SEP>install<SEP>--frozen-lockfile<SEP>--prefer-offline" && \
     assert_log_contains "default ad-hoc install" "pnpm<SEP>tauri<SEP>build<SEP>--bundles<SEP>app" && \
     assert_log_contains "default ad-hoc install" "codesign<SEP>--verify<SEP>--deep<SEP>--strict<SEP>apps/desktop/target/release/bundle/macos/Scriber.app" && \
     assert_log_contains "default ad-hoc install" "ditto<SEP>apps/desktop/target/release/bundle/macos/Scriber.app<SEP>/Applications/Scriber.app.new" && \
     assert_log_contains "default ad-hoc install" "mv<SEP>/Applications/Scriber.app.new<SEP>/Applications/Scriber.app" && \
     assert_log_not_contains_prefix "default ad-hoc install" "security<SEP>" && \
     assert_log_not_contains_prefix "default ad-hoc install" "codesign<SEP>--sign" && \
     assert_log_not_contains_prefix "default ad-hoc install" "xcrun<SEP>" && \
     assert_log_not_contains_prefix "default ad-hoc install" "spctl<SEP>" && \
     [ -d "$CASE_DIR/fake-apps/Scriber.app" ]; then
  pass_case "zero-config default install uses ad-hoc verify and staged copy"
fi

# =============================================================================
# 5. --build-only: skips running-app guard and /Applications copy
# =============================================================================
setup_case "build-only-adhoc"
run_installer --env STUB_PGREP_RUNNING=1 -- --build-only
if [ "$LAST_RC" -ne 0 ]; then
  fail_case "build-only ad-hoc" "exit $LAST_RC: $("$REAL_CAT" "$LAST_ERR")"
elif assert_log_contains "build-only ad-hoc" "codesign<SEP>--verify<SEP>--deep<SEP>--strict<SEP>apps/desktop/target/release/bundle/macos/Scriber.app" && \
     assert_log_not_contains_prefix "build-only ad-hoc" "pgrep<SEP>" && \
     assert_log_not_contains_prefix "build-only ad-hoc" "/Applications/" && \
     assert_log_not_contains_prefix "build-only ad-hoc" "security<SEP>" && \
     assert_log_not_contains_prefix "build-only ad-hoc" "xcrun<SEP>"; then
  pass_case "--build-only skips pgrep and /Applications install"
fi

# =============================================================================
# 6. Local ad-hoc archive mode
# =============================================================================
setup_case "adhoc-archive"
run_installer -- --build-only --archive "$CASE_DIR/out/Scriber-adhoc.zip"
if [ "$LAST_RC" -ne 0 ]; then
  fail_case "ad-hoc archive" "exit $LAST_RC: $("$REAL_CAT" "$LAST_ERR")"
elif [ ! -f "$CASE_DIR/out/Scriber-adhoc.zip" ]; then
  fail_case "ad-hoc archive" "expected archive at $CASE_DIR/out/Scriber-adhoc.zip"
elif assert_log_not_contains_prefix "adhoc-archive" "security<SEP>" && \
     assert_log_not_contains_prefix "adhoc-archive" "xcrun<SEP>" && \
     assert_log_not_contains_prefix "adhoc-archive" "spctl<SEP>" && \
     assert_log_not_contains_prefix "adhoc-archive" "pgrep<SEP>" && \
     assert_no_scratch_left "adhoc-archive" "$CASE_DIR/out"; then
  # Verify two codesign --verify calls: built bundle and extracted archive bundle.
  verify_count=$(grep -Fc "codesign<SEP>--verify<SEP>--deep<SEP>--strict<SEP>" "$STUB_LOG" || true)
  if [ "$verify_count" -ne 2 ]; then
    fail_case "ad-hoc archive" "expected 2 codesign --verify calls, got $verify_count"
  else
    pass_case "local ad-hoc archive builds, verifies round-trip, publishes, and cleans up"
  fi
fi

# =============================================================================
# 7. Mode triggers and config preflight rejections (all before building)
# =============================================================================
check_preflight_reject() {
  local id=$1
  shift
  setup_case "preflight-$id"
  run_installer "$@"
  if [ "$LAST_RC" -eq 0 ]; then
    fail_case "preflight $id" "expected failure, got exit 0"
  elif assert_log_empty "preflight $id"; then
    pass_case "preflight rejects $id before building"
  fi
}

check_preflight_reject "notarize-without-identity" -- --build-only --notarize
check_preflight_reject "distribution-without-identity" --env SCRIBER_SIGN_MODE=distribution -- --build-only
check_preflight_reject "empty-explicit-identity" --env SCRIBER_SIGN_IDENTITY= -- --build-only
check_preflight_reject "empty-explicit-sign-env" --env SCRIBER_SIGN_ENV= -- --build-only
check_preflight_reject "missing-explicit-sign-env" --env "SCRIBER_SIGN_ENV=$CASE_DIR/missing.env" -- --build-only
check_preflight_reject "unsupported-mode" --env SCRIBER_SIGN_MODE=custom -- --build-only
check_preflight_reject "adhoc-conflicts-notarize" --env SCRIBER_SIGN_MODE=adhoc -- --build-only --notarize
check_preflight_reject "bad-team-id-short" \
  --env "SCRIBER_SIGN_IDENTITY=Developer ID Application: Example Corp (ABCDE12345)" \
  --env SCRIBER_SIGN_TEAM_ID=SHORT -- --build-only
check_preflight_reject "bad-team-id-punct" \
  --env "SCRIBER_SIGN_IDENTITY=Developer ID Application: Example Corp (ABCDE12345)" \
  --env SCRIBER_SIGN_TEAM_ID=ABCDE-1234 -- --build-only
check_preflight_reject "password-without-keychain" \
  --env "SCRIBER_SIGN_IDENTITY=Developer ID Application: Example Corp (ABCDE12345)" \
  --env SCRIBER_SIGN_KEYCHAIN_PASSWORD=synthetic-pass -- --build-only
check_preflight_reject "non-dev-id-identity" \
  --env "SCRIBER_SIGN_IDENTITY=Developer ID Installer: Example Corp (ABCDE12345)" -- --build-only
check_preflight_reject "notarize-missing-profile" \
  --env "SCRIBER_SIGN_IDENTITY=Developer ID Application: Example Corp (ABCDE12345)" -- --build-only --notarize

# Default ~/.config/scriber/signing.env present with missing identity fails closed.
setup_case "preflight-default-file-empty"
"$REAL_MKDIR" -p "$CASE_DIR/home/.config/scriber"
printf '# empty config file triggers distribution mode\n' > "$CASE_DIR/home/.config/scriber/signing.env"
run_installer -- --build-only
if [ "$LAST_RC" -eq 0 ]; then
  fail_case "default signing.env present without identity" "expected failure"
elif assert_log_empty "default signing.env present without identity"; then
  pass_case "default signing.env present requires Developer ID signing"
fi

# Default ~/.config/scriber/signing.env present with SCRIBER_SIGN_MODE=adhoc conflicts and fails closed.
setup_case "preflight-default-file-conflicts-adhoc"
"$REAL_MKDIR" -p "$CASE_DIR/home/.config/scriber"
printf 'SCRIBER_SIGN_IDENTITY=Developer ID Application: Example Corp (ABCDE12345)\n' \
  > "$CASE_DIR/home/.config/scriber/signing.env"
run_installer --env SCRIBER_SIGN_MODE=adhoc -- --build-only
if [ "$LAST_RC" -eq 0 ]; then
  fail_case "adhoc conflicts with default signing.env" "expected failure"
elif assert_log_empty "adhoc conflicts with default signing.env"; then
  pass_case "SCRIBER_SIGN_MODE=adhoc conflicts with default signing.env"
fi

# Non-leading tilde and ~user paths must remain literal (only leading ~/ expands).
setup_case "tilde-only-leading-expanded"
run_installer \
  --env "SCRIBER_SIGN_IDENTITY=Developer ID Application: Example Corp (ABCDE12345)" \
  --env "SCRIBER_SIGN_KEYCHAIN=/tmp/~/literal.keychain-db" \
  --env "SCRIBER_NOTARY_KEYCHAIN=~other/notary.keychain-db" \
  --env "SCRIBER_NOTARY_KEYCHAIN_PROFILE=test-profile" \
  -- --build-only --notarize
if [ "$LAST_RC" -ne 0 ]; then
  fail_case "non-leading tilde literal" "exit $LAST_RC: $("$REAL_CAT" "$LAST_ERR")"
elif assert_log_contains "non-leading tilde literal" "security<SEP>find-identity<SEP>-v<SEP>-p<SEP>codesigning<SEP>/tmp/~/literal.keychain-db" && \
     grep -Fq -- "--keychain<SEP>~other/notary.keychain-db<SEP>" "$STUB_LOG"; then
  pass_case "only leading ~/ expands on keychain paths"
fi

# Unreadable explicit signing env file (directory and chmod 000 file).
setup_case "preflight-unreadable-dir"
"$REAL_MKDIR" -p "$CASE_DIR/not-a-file"
run_installer --env "SCRIBER_SIGN_ENV=$CASE_DIR/not-a-file" -- --build-only
if [ "$LAST_RC" -eq 0 ]; then
  fail_case "unreadable directory SCRIBER_SIGN_ENV" "expected failure"
elif assert_log_empty "unreadable directory SCRIBER_SIGN_ENV"; then
  pass_case "explicit directory SCRIBER_SIGN_ENV rejected before building"
fi

if [ "$(id -u)" -ne 0 ]; then
  setup_case "preflight-unreadable-chmod000"
  printf 'SCRIBER_SIGN_MODE=distribution\n' > "$CASE_DIR/secret.env"
  "$REAL_CHMOD" 000 "$CASE_DIR/secret.env"
  run_installer --env "SCRIBER_SIGN_ENV=$CASE_DIR/secret.env" -- --build-only
  "$REAL_CHMOD" 600 "$CASE_DIR/secret.env"
  if [ "$LAST_RC" -eq 0 ]; then
    fail_case "unreadable chmod 000 SCRIBER_SIGN_ENV" "expected failure"
  elif assert_log_empty "unreadable chmod 000 SCRIBER_SIGN_ENV"; then
    pass_case "explicit unreadable SCRIBER_SIGN_ENV rejected before building"
  fi
fi

# Malformed assignments in default signing.env must fail without executing text.
setup_case "preflight-malformed-no-exec"
"$REAL_MKDIR" -p "$CASE_DIR/home/.config/scriber"
pwn_marker="$CASE_DIR/pwned-marker"
"$REAL_CAT" > "$CASE_DIR/home/.config/scriber/signing.env" <<EOF
# comment
\$(touch "$pwn_marker")
EOF
run_installer -- --build-only
if [ "$LAST_RC" -eq 0 ]; then
  fail_case "malformed assignment without =" "expected failure"
elif [ -e "$pwn_marker" ]; then
  fail_case "malformed assignment without =" "configuration text was executed!"
elif assert_log_empty "malformed assignment without ="; then
  pass_case "malformed line rejected without executing configuration text"
fi

setup_case "preflight-malformed-key"
"$REAL_MKDIR" -p "$CASE_DIR/home/.config/scriber"
"$REAL_CAT" > "$CASE_DIR/home/.config/scriber/signing.env" <<EOF
export SCRIBER_SIGN_IDENTITY=Developer ID Application: Example Corp (ABCDE12345)
EOF
run_installer -- --build-only
if [ "$LAST_RC" -eq 0 ]; then
  fail_case "malformed export assignment" "expected failure"
elif assert_log_empty "malformed export assignment"; then
  pass_case "malformed export key rejected before building"
fi

# =============================================================================
# 8. Literal KEY=VALUE parsing, ~/ expansion, unknown keys, and env precedence
# =============================================================================
setup_case "literal-parsing-and-full-notarize-archive"
"$REAL_MKDIR" -p "$CASE_DIR/home/.config/scriber"
pwn_val="$CASE_DIR/pwned-value"
literal_id="Developer ID Application: Acme (R&D) = Labs (ABCDE12345)"
literal_pw="synth-pw=with=eq (1) \$(touch $pwn_val)"
literal_profile="notary=profile (1)"
"$REAL_CAT" > "$CASE_DIR/home/.config/scriber/signing.env" <<EOF
# Comment line with leading/trailing space
   # Indented comment

UNKNOWN_WELL_FORMED_KEY=ignored=value (x)
SCRIBER_SIGN_ENV=/should/be/ignored/by/file
SCRIBER_SIGN_MODE=distribution
SCRIBER_SIGN_IDENTITY=$literal_id
SCRIBER_SIGN_TEAM_ID=ABCDE12345
SCRIBER_SIGN_KEYCHAIN=~/Library/Keychains/sign.keychain-db
SCRIBER_SIGN_KEYCHAIN_PASSWORD=$literal_pw
SCRIBER_NOTARY_KEYCHAIN=~/Library/Keychains/notary.keychain-db
SCRIBER_NOTARY_KEYCHAIN_PROFILE=$literal_profile
EOF

archive_out="$CASE_DIR/out/Scriber-dist.zip"
run_installer \
  --env "STUB_IDENTITY_NAME=$literal_id" \
  --env "STUB_CODESIGN_AUTHORITY=$literal_id" \
  --env "STUB_CODESIGN_TEAM_ID=ABCDE12345" \
  -- --build-only --notarize --archive "$archive_out"

if [ "$LAST_RC" -ne 0 ]; then
  fail_case "full literal notarize-to-archive" "exit $LAST_RC: $("$REAL_CAT" "$LAST_ERR")"
elif [ -e "$pwn_val" ]; then
  fail_case "full literal notarize-to-archive" "value text was executed!"
elif [ ! -f "$archive_out" ]; then
  fail_case "full literal notarize-to-archive" "expected published archive at $archive_out"
else
  # Verify exact sequence and argument vectors using Node.
  if ! "$REAL_NODE" -e '
    const fs = require("fs");
    const lines = fs.readFileSync(process.argv[1], "utf8").trim().split("\n");
    const home = process.argv[2];
    const id = process.argv[3];
    const pw = process.argv[4];
    const profile = process.argv[5];
    const signKc = `${home}/Library/Keychains/sign.keychain-db`;
    const notaryKc = `${home}/Library/Keychains/notary.keychain-db`;
    const app = "apps/desktop/target/release/bundle/macos/Scriber.app";
    const ent = "apps/desktop/src-tauri/Entitlements.plist";
    const fp = "0123456789ABCDEF0123456789ABCDEF01234567";

    const expected = [
      ["pnpm", "install", "--frozen-lockfile", "--prefer-offline"],
      ["pnpm", "tauri", "build", "--bundles", "app"],
      ["security", "unlock-keychain", "-p", pw, signKc],
      ["security", "find-identity", "-v", "-p", "codesigning", signKc],
      ["codesign", "--sign", fp, "--force", "--options", "runtime", "--timestamp", "--entitlements", ent, "--keychain", signKc, app],
      ["codesign", "--verify", "--deep", "--strict", "--verbose=4", app],
      ["codesign", "--display", "--verbose=4", app],
      ["ditto", "-c", "-k", "--keepParent", app, /^.*\/scriber-notary\.[^/]+\/Scriber\.zip$/],
      ["xcrun", "notarytool", "submit", /^.*\/scriber-notary\.[^/]+\/Scriber\.zip$/, "--keychain-profile", profile, "--keychain", notaryKc, "--wait", "--output-format", "json"],
      ["xcrun", "stapler", "staple", app],
      ["xcrun", "stapler", "validate", app],
      ["spctl", "--assess", "-vvv", "--type", "execute", app],
      ["ditto", "-c", "-k", "--keepParent", app, /^.*\/\.scriber-archive\.[^/]+\/Scriber-dist\.zip$/],
      ["ditto", "-x", "-k", /^.*\/\.scriber-archive\.[^/]+\/Scriber-dist\.zip$/, /^.*\/scriber-extract\.[^/]+$/],
      ["codesign", "--verify", "--deep", "--strict", /^.*\/scriber-extract\.[^/]+\/Scriber\.app$/],
      ["xcrun", "stapler", "validate", /^.*\/scriber-extract\.[^/]+\/Scriber\.app$/],
    ];

    if (lines.length !== expected.length) {
      console.error(`expected ${expected.length} calls, got ${lines.length}:\n${lines.join("\n")}`);
      process.exit(1);
    }
    for (let i = 0; i < expected.length; i++) {
      const actual = lines[i].split("<SEP>");
      const exp = expected[i];
      if (actual.length !== exp.length) {
        console.error(`call ${i}: expected ${exp.length} args, got ${actual.length}: ${JSON.stringify(actual)}`);
        process.exit(1);
      }
      for (let j = 0; j < exp.length; j++) {
        if (exp[j] instanceof RegExp) {
          if (!exp[j].test(actual[j])) {
            console.error(`call ${i} arg ${j}: ${JSON.stringify(actual[j])} did not match ${exp[j]}`);
            process.exit(1);
          }
        } else if (actual[j] !== exp[j]) {
          console.error(`call ${i} arg ${j}: expected ${JSON.stringify(exp[j])}, got ${JSON.stringify(actual[j])}`);
          process.exit(1);
        }
      }
    }
    // Confirm the notary submission zip and final archive zip were distinct paths.
    const notaryZip = lines[7].split("<SEP>")[5];
    const archiveZip = lines[12].split("<SEP>")[5];
    if (notaryZip === archiveZip) {
      console.error("expected independent notarization and archive zip paths");
      process.exit(1);
    }
  ' "$STUB_LOG" "$CASE_DIR/home" "$literal_id" "$literal_pw" "$literal_profile"; then
    fail_case "full literal notarize-to-archive" "argument vector or ordering mismatch"
  elif assert_no_scratch_left "full literal notarize-to-archive" "$CASE_DIR/out"; then
    pass_case "literal parsing, ~/ expansion, exact argv ordering, and full notarize-to-archive flow"
  fi
fi

# Process env takes precedence even when explicitly empty.
setup_case "env-precedence-empty-identity"
"$REAL_CAT" > "$CASE_DIR/custom.env" <<'EOF'
SCRIBER_SIGN_IDENTITY=Developer ID Application: Example Corp (ABCDE12345)
SCRIBER_SIGN_TEAM_ID=ABCDE12345
EOF
run_installer \
  --env "SCRIBER_SIGN_ENV=$CASE_DIR/custom.env" \
  --env "SCRIBER_SIGN_IDENTITY=" \
  -- --build-only
if [ "$LAST_RC" -eq 0 ]; then
  fail_case "empty process env overrides file identity" "expected failure"
elif assert_log_empty "empty process env overrides file identity"; then
  pass_case "explicitly empty process env SCRIBER_SIGN_IDENTITY overrides signing file"
fi

setup_case "env-precedence-empty-optional-overrides"
"$REAL_CAT" > "$CASE_DIR/custom.env" <<'EOF'
SCRIBER_SIGN_IDENTITY=Developer ID Application: Example Corp (ABCDE12345)
SCRIBER_SIGN_TEAM_ID=ABCDE12345
SCRIBER_SIGN_KEYCHAIN=~/Library/Keychains/sign.keychain-db
SCRIBER_SIGN_KEYCHAIN_PASSWORD=file-pass
SCRIBER_NOTARY_KEYCHAIN=~/Library/Keychains/notary.keychain-db
SCRIBER_NOTARY_KEYCHAIN_PROFILE=file-profile
EOF
run_installer \
  --env "SCRIBER_SIGN_ENV=$CASE_DIR/custom.env" \
  --env "SCRIBER_SIGN_KEYCHAIN=" \
  --env "SCRIBER_SIGN_KEYCHAIN_PASSWORD=" \
  --env "SCRIBER_NOTARY_KEYCHAIN=" \
  --env "SCRIBER_SIGN_TEAM_ID=" \
  --env "STUB_CODESIGN_TEAM_ID=ZZZZZ99999" \
  -- --build-only --notarize
if [ "$LAST_RC" -ne 0 ]; then
  fail_case "empty optional env overrides" "exit $LAST_RC: $("$REAL_CAT" "$LAST_ERR")"
elif assert_log_not_contains_prefix "empty optional env overrides" "security<SEP>unlock-keychain" && \
     assert_log_contains "empty optional env overrides" "security<SEP>find-identity<SEP>-v<SEP>-p<SEP>codesigning" && \
     assert_log_not_contains_prefix "empty optional env overrides" "--keychain<SEP>" && \
     assert_no_scratch_left "empty optional env overrides"; then
  pass_case "explicitly empty process env overrides optional keychains, password, and Team ID"
fi

# =============================================================================
# 9. Unlock failure with password echoed by stub and Bash xtrace enabled
# =============================================================================
setup_case "unlock-fail-xtrace-no-leak"
secret_pw="synthetic-unlock-pass=99 (must-not-appear)"
run_installer \
  --xtrace \
  --env "SCRIBER_SIGN_IDENTITY=Developer ID Application: Example Corp (ABCDE12345)" \
  --env "SCRIBER_SIGN_KEYCHAIN=$CASE_DIR/fake.keychain-db" \
  --env "SCRIBER_SIGN_KEYCHAIN_PASSWORD=$secret_pw" \
  --env "STUB_SECURITY_UNLOCK_FAIL=1" \
  --env "STUB_SECURITY_UNLOCK_ECHO_PW=1" \
  -- --build-only
if [ "$LAST_RC" -eq 0 ]; then
  fail_case "unlock failure xtrace no-leak" "expected non-zero exit"
elif grep -Fq -- "$secret_pw" "$LAST_OUT" "$LAST_ERR"; then
  fail_case "unlock failure xtrace no-leak" "password was disclosed in stdout or stderr!"
elif assert_log_not_contains_prefix "unlock failure xtrace no-leak" "codesign<SEP>--sign"; then
  pass_case "unlock failure under bash -x never discloses password"
fi

setup_case "unlock-fail-xtrace-file-no-leak"
secret_file_pw="synthetic-file-pw=77 (keep-private)"
"$REAL_CAT" > "$CASE_DIR/unlock-fail.env" <<EOF
SCRIBER_SIGN_IDENTITY=Developer ID Application: Example Corp (ABCDE12345)
SCRIBER_SIGN_KEYCHAIN=$CASE_DIR/fake.keychain-db
SCRIBER_SIGN_KEYCHAIN_PASSWORD=$secret_file_pw
EOF
run_installer \
  --xtrace \
  --env "SCRIBER_SIGN_ENV=$CASE_DIR/unlock-fail.env" \
  --env "STUB_SECURITY_UNLOCK_FAIL=1" \
  --env "STUB_SECURITY_UNLOCK_ECHO_PW=1" \
  -- --build-only
if [ "$LAST_RC" -eq 0 ]; then
  fail_case "unlock failure from file under xtrace" "expected non-zero exit"
elif grep -Fq -- "$secret_file_pw" "$LAST_OUT" "$LAST_ERR"; then
  fail_case "unlock failure from file under xtrace" "file password was disclosed in stdout or stderr!"
elif assert_log_not_contains_prefix "unlock failure from file under xtrace" "codesign<SEP>--sign"; then
  pass_case "unlock failure from signing file under bash -x never discloses password"
fi

# =============================================================================
# 10. Exact identity resolution rejections
# =============================================================================
check_identity_reject() {
  local id=$1
  local find_text=$2
  local want_id=${3:-Developer ID Application: Example Corp (ABCDE12345)}
  setup_case "identity-$id"
  printf '%s\n' "$find_text" > "$CASE_DIR/find.out"
  run_installer \
    --env "SCRIBER_SIGN_IDENTITY=$want_id" \
    --env "STUB_SECURITY_FIND_OUT_FILE=$CASE_DIR/find.out" \
    -- --build-only
  if [ "$LAST_RC" -eq 0 ]; then
    fail_case "identity $id" "expected failure"
  elif assert_log_not_contains_prefix "identity $id" "codesign<SEP>--sign"; then
    pass_case "identity check rejects $id"
  fi
}

check_identity_reject "missing" "     0 valid identities found"
check_identity_reject "substring-only" \
  '  1) 0123456789ABCDEF0123456789ABCDEF01234567 "Developer ID Application: Example Corp (ABCDE12345) Extra"'
check_identity_reject "regex-dot-literal" \
  '  1) 0123456789ABCDEF0123456789ABCDEF01234567 "Developer ID Application: Example IncX (ABCDE12345)"' \
  "Developer ID Application: Example Inc. (ABCDE12345)"
check_identity_reject "ambiguous-duplicate" \
  '  1) 0123456789ABCDEF0123456789ABCDEF01234567 "Developer ID Application: Example Corp (ABCDE12345)"
  2) FEDCBA9876543210FEDCBA9876543210FEDCBA98 "Developer ID Application: Example Corp (ABCDE12345)"'
check_identity_reject "expired-status-suffix" \
  '  1) 0123456789ABCDEF0123456789ABCDEF01234567 "Developer ID Application: Example Corp (ABCDE12345)" (CSSMERR_TP_CERT_EXPIRED)'

# =============================================================================
# 11. Wrong signature verification and display metadata rejections
# =============================================================================
setup_case "codesign-verify-fail"
run_installer \
  --env "SCRIBER_SIGN_IDENTITY=Developer ID Application: Example Corp (ABCDE12345)" \
  --env "SCRIBER_NOTARY_KEYCHAIN_PROFILE=test-profile" \
  --env "STUB_CODESIGN_VERIFY_EXIT=1" \
  -- --build-only --notarize
if [ "$LAST_RC" -eq 0 ]; then
  fail_case "codesign verify fail" "expected failure"
elif assert_log_not_contains_prefix "codesign verify fail" "xcrun<SEP>"; then
  pass_case "codesign --verify failure blocks downstream notarization"
fi

check_display_reject() {
  local id=$1
  local display_text=$2
  setup_case "display-$id"
  printf '%s\n' "$display_text" > "$CASE_DIR/display.out"
  run_installer \
    --env "SCRIBER_SIGN_IDENTITY=Developer ID Application: Example Corp (ABCDE12345)" \
    --env "SCRIBER_SIGN_TEAM_ID=ABCDE12345" \
    --env "SCRIBER_NOTARY_KEYCHAIN_PROFILE=test-profile" \
    --env "STUB_CODESIGN_DISPLAY_FILE=$CASE_DIR/display.out" \
    -- --build-only --notarize
  if [ "$LAST_RC" -eq 0 ]; then
    fail_case "display metadata $id" "expected failure"
  elif assert_log_not_contains_prefix "display metadata $id" "xcrun<SEP>"; then
    pass_case "codesign --display rejects $id"
  fi
}

check_display_reject "wrong-first-authority" \
'CodeDirectory v=20500 size=1000 flags=0x10000(runtime) hashes=10+2 location=embedded
Authority=Developer ID Application: Other Corp (ABCDE12345)
Authority=Developer ID Application: Example Corp (ABCDE12345)
Timestamp=Dec 13, 2026 at 12:00:00 PM
TeamIdentifier=ABCDE12345'

check_display_reject "missing-runtime-bit" \
'CodeDirectory v=20500 size=1000 flags=0x2(adhoc) hashes=10+2 location=embedded
Authority=Developer ID Application: Example Corp (ABCDE12345)
Timestamp=Dec 13, 2026 at 12:00:00 PM
TeamIdentifier=ABCDE12345'

check_display_reject "wrong-bit-0x100000" \
'CodeDirectory v=20500 size=1000 flags=0x100000 hashes=10+2 location=embedded
Authority=Developer ID Application: Example Corp (ABCDE12345)
Timestamp=Dec 13, 2026 at 12:00:00 PM
TeamIdentifier=ABCDE12345'

check_display_reject "missing-secure-timestamp" \
'CodeDirectory v=20500 size=1000 flags=0x10000(runtime) hashes=10+2 location=embedded
Authority=Developer ID Application: Example Corp (ABCDE12345)
Signed Time=Dec 13, 2026 at 12:00:00 PM
TeamIdentifier=ABCDE12345'

check_display_reject "timestamp-none" \
'CodeDirectory v=20500 size=1000 flags=0x10000(runtime) hashes=10+2 location=embedded
Authority=Developer ID Application: Example Corp (ABCDE12345)
Timestamp=none
TeamIdentifier=ABCDE12345'

check_display_reject "team-id-not-set" \
'CodeDirectory v=20500 size=1000 flags=0x10000(runtime) hashes=10+2 location=embedded
Authority=Developer ID Application: Example Corp (ABCDE12345)
Timestamp=Dec 13, 2026 at 12:00:00 PM
TeamIdentifier=not set'

check_display_reject "team-id-mismatch" \
'CodeDirectory v=20500 size=1000 flags=0x10000(runtime) hashes=10+2 location=embedded
Authority=Developer ID Application: Example Corp (ABCDE12345)
Timestamp=Dec 13, 2026 at 12:00:00 PM
TeamIdentifier=OTHER99999'

# Combined runtime bit 0x10200(runtime,kill) must be accepted.
setup_case "display-combined-runtime-bit"
run_installer \
  --env "SCRIBER_SIGN_IDENTITY=Developer ID Application: Example Corp (ABCDE12345)" \
  --env "STUB_CODESIGN_FLAGS=0x10200(runtime,kill)" \
  -- --build-only
if [ "$LAST_RC" -ne 0 ]; then
  fail_case "display combined runtime bit" "expected success, got $LAST_RC: $("$REAL_CAT" "$LAST_ERR")"
else
  pass_case "codesign --display accepts combined runtime flag 0x10200"
fi

# =============================================================================
# 12. Notarization JSON, exit code, and stapling sequence failure handling
# =============================================================================
check_notary_reject() {
  local id=$1
  local exit_code=$2
  local json_body=$3
  setup_case "notary-$id"
  printf '%s' "$json_body" > "$CASE_DIR/notary.json"
  run_installer \
    --env "SCRIBER_SIGN_IDENTITY=Developer ID Application: Example Corp (ABCDE12345)" \
    --env "SCRIBER_NOTARY_KEYCHAIN_PROFILE=test-profile" \
    --env "STUB_NOTARY_EXIT=$exit_code" \
    --env "STUB_NOTARY_JSON_FILE=$CASE_DIR/notary.json" \
    -- --build-only --notarize --archive "$CASE_DIR/out/should-not-exist.zip"
  if [ "$LAST_RC" -eq 0 ]; then
    fail_case "notary $id" "expected failure"
  elif assert_log_not_contains_prefix "notary $id" "xcrun<SEP>stapler" && \
       assert_log_not_contains_prefix "notary $id" "spctl<SEP>" && \
       [ ! -e "$CASE_DIR/out/should-not-exist.zip" ] && \
       assert_no_scratch_left "notary $id" "$CASE_DIR/out"; then
    pass_case "notarytool rejects $id with no downstream work and cleans scratch"
  fi
}

check_notary_reject "nonzero-exit-with-accepted-json" 1 '{"status":"Accepted"}'
check_notary_reject "malformed-json" 0 '{not valid json'
check_notary_reject "status-invalid" 0 '{"id":"sub-1","status":"Invalid"}'
check_notary_reject "status-in-progress" 0 '{"id":"sub-1","status":"In Progress"}'
check_notary_reject "status-lowercase" 0 '{"id":"sub-1","status":"accepted"}'
check_notary_reject "status-in-message-only" 0 '{"message":"\"status\":\"Accepted\"","status":"Invalid"}'
check_notary_reject "nested-status-only" 0 '{"result":{"status":"Accepted"}}'
check_notary_reject "non-string-status" 0 '{"status":["Accepted"]}'

# Stapling sequence stops on stapler staple failure before validate or spctl.
setup_case "staple-fail"
run_installer \
  --env "SCRIBER_SIGN_IDENTITY=Developer ID Application: Example Corp (ABCDE12345)" \
  --env "SCRIBER_NOTARY_KEYCHAIN_PROFILE=test-profile" \
  --env "STUB_STAPLER_STAPLE_EXIT=1" \
  -- --build-only --notarize
if [ "$LAST_RC" -eq 0 ]; then
  fail_case "stapler staple fail" "expected failure"
elif assert_log_not_contains_prefix "stapler staple fail" "xcrun<SEP>stapler<SEP>validate" && \
     assert_log_not_contains_prefix "stapler staple fail" "spctl<SEP>"; then
  pass_case "stapler staple failure stops before validate and spctl"
fi

# Stapling sequence stops on stapler validate failure before spctl.
setup_case "stapler-validate-fail"
run_installer \
  --env "SCRIBER_SIGN_IDENTITY=Developer ID Application: Example Corp (ABCDE12345)" \
  --env "SCRIBER_NOTARY_KEYCHAIN_PROFILE=test-profile" \
  --env "STUB_STAPLER_VALIDATE_EXIT=1" \
  -- --build-only --notarize
if [ "$LAST_RC" -eq 0 ]; then
  fail_case "stapler validate fail" "expected failure"
elif assert_log_not_contains_prefix "stapler validate fail" "spctl<SEP>"; then
  pass_case "stapler validate failure stops before spctl"
fi

# spctl failure blocks archive publication.
setup_case "spctl-fail"
run_installer \
  --env "SCRIBER_SIGN_IDENTITY=Developer ID Application: Example Corp (ABCDE12345)" \
  --env "SCRIBER_NOTARY_KEYCHAIN_PROFILE=test-profile" \
  --env "STUB_SPCTL_EXIT=1" \
  -- --build-only --notarize --archive "$CASE_DIR/out/blocked.zip"
if [ "$LAST_RC" -eq 0 ]; then
  fail_case "spctl fail" "expected failure"
elif [ -e "$CASE_DIR/out/blocked.zip" ]; then
  fail_case "spctl fail" "archive should not have been published"
elif assert_no_scratch_left "spctl fail" "$CASE_DIR/out"; then
  pass_case "spctl failure stops before archiving"
fi

# =============================================================================
# 13. Archive round-trip validation failure preserves prior ZIP & cleans scratch
# =============================================================================
setup_case "archive-roundtrip-codesign-fail"
prior_zip="$CASE_DIR/out/Scriber.zip"
printf 'prior-good-release\n' > "$prior_zip"
run_installer \
  --env "SCRIBER_SIGN_IDENTITY=Developer ID Application: Example Corp (ABCDE12345)" \
  --env "STUB_CODESIGN_VERIFY_EXTRACTED_EXIT=1" \
  -- --build-only --archive "$prior_zip"
if [ "$LAST_RC" -eq 0 ]; then
  fail_case "archive round-trip codesign fail" "expected failure"
elif [ "$("$REAL_CAT" "$prior_zip")" != "prior-good-release" ]; then
  fail_case "archive round-trip codesign fail" "prior destination ZIP was overwritten!"
elif assert_no_scratch_left "archive round-trip codesign fail" "$CASE_DIR/out"; then
  pass_case "archive round-trip codesign failure preserves prior ZIP and cleans scratch"
fi

setup_case "archive-roundtrip-stapler-fail"
prior_zip="$CASE_DIR/out/Scriber-notarized.zip"
printf 'prior-notarized-release\n' > "$prior_zip"
run_installer \
  --env "SCRIBER_SIGN_IDENTITY=Developer ID Application: Example Corp (ABCDE12345)" \
  --env "SCRIBER_NOTARY_KEYCHAIN_PROFILE=test-profile" \
  --env "STUB_STAPLER_VALIDATE_EXTRACTED_EXIT=1" \
  -- --build-only --notarize --archive "$prior_zip"
if [ "$LAST_RC" -eq 0 ]; then
  fail_case "archive round-trip stapler fail" "expected failure"
elif [ "$("$REAL_CAT" "$prior_zip")" != "prior-notarized-release" ]; then
  fail_case "archive round-trip stapler fail" "prior destination ZIP was overwritten!"
elif assert_no_scratch_left "archive round-trip stapler fail" "$CASE_DIR/out"; then
  pass_case "archive round-trip stapler failure preserves prior ZIP and cleans scratch"
fi

setup_case "archive-roundtrip-missing-app"
prior_zip="$CASE_DIR/out/Scriber-empty.zip"
printf 'prior-empty-test\n' > "$prior_zip"
run_installer \
  --env "STUB_DITTO_EXTRACT_EMPTY=1" \
  -- --build-only --archive "$prior_zip"
if [ "$LAST_RC" -eq 0 ]; then
  fail_case "archive round-trip missing app" "expected failure"
elif [ "$("$REAL_CAT" "$prior_zip")" != "prior-empty-test" ]; then
  fail_case "archive round-trip missing app" "prior destination ZIP was overwritten!"
elif assert_no_scratch_left "archive round-trip missing app" "$CASE_DIR/out"; then
  pass_case "archive round-trip missing app preserves prior ZIP and cleans scratch"
fi

echo "test-install-signing: $pass_count passed, $fail_count failed" >&2
[ "$fail_count" -eq 0 ]
