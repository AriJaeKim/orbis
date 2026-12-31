#!/bin/sh
{
# Parse the whole block before running anything so a broken pipe cannot drop "$@".
# Orbis installer for macOS and Linux (POSIX sh, LF line endings).
# Downloads the matching GitHub Release archive, verifies SHA-256 (fail-closed),
# and installs the native Rust binaries into a user-controlled directory.
#
# One-liner:
#   curl -fsSL https://raw.githubusercontent.com/AriJaeKim/orbis/main/install.sh | sh
#
# Options / environment overrides:
#   --version <tag>    / ORBIS_VERSION          Release tag (e.g. v0.1.0) or "latest"
#   --dir <path>       / ORBIS_INSTALL_DIR      Install directory (default: $HOME/.fleet-watch/bin)
#   --repo <o/r>       / ORBIS_REPO             GitHub owner/repo (default: AriJaeKim/orbis)
#   --base-url <url>   / ORBIS_BASE_URL         Optional download base URL (still SHA-256 verified)
#   --dry-run          / ORBIS_DRY_RUN=1        Resolve and print without modifying disk
#   --install-service  / ORBIS_INSTALL_SERVICE=1 Run fw-daemon --install-service after install
#   --no-path          / ORBIS_NO_PATH=1        Skip PATH guidance output

set -eu

# Named constants (no magic numbers)
DEFAULT_REPO="AriJaeKim/orbis"
DEFAULT_VERSION="latest"
DEFAULT_SUBDIR=".fleet-watch/bin"
ASSET_PREFIX="fleet-watch"
CHECKSUMS_FILENAME="SHA256SUMS.txt"
HTTP_CONNECT_TIMEOUT_SECONDS=60
HTTP_DOWNLOAD_MAX_SECONDS=600
SHA256_HEX_LENGTH=64
BINARY_FILE_MODE="0755"
REQUIRED_BINARIES="fleet-watch fw-daemon fw-hook-shim fw-mcp"
OPTIONAL_DOCS="LICENSE NOTICE"

REPO="${ORBIS_REPO:-$DEFAULT_REPO}"
VERSION="${ORBIS_VERSION:-$DEFAULT_VERSION}"
if [ -n "${ORBIS_INSTALL_DIR:-}" ]; then INSTALL_DIR="$ORBIS_INSTALL_DIR"
elif [ -n "${HOME:-}" ]; then INSTALL_DIR="${HOME}/${DEFAULT_SUBDIR}"
else INSTALL_DIR=""; fi
BASE_URL="${ORBIS_BASE_URL:-}"
DRY_RUN="${ORBIS_DRY_RUN:-0}"
INSTALL_SERVICE="${ORBIS_INSTALL_SERVICE:-0}"
NO_PATH="${ORBIS_NO_PATH:-0}"

usage() {
  cat <<'EOF'
Usage: install.sh [options]

Options:
  --version <tag>     Release tag (e.g. v0.1.0) or "latest" (default: latest)
  --dir <path>        Install directory (default: $HOME/.fleet-watch/bin)
  --repo <owner/repo> GitHub repository (default: AriJaeKim/orbis)
  --base-url <url>    Override download base URL (SHA-256 still verified)
  --dry-run           Resolve release and print plan without writing files
  --install-service   Opt in to persistent startup via fw-daemon --install-service
  --no-path           Do not print PATH export instructions
  -h, --help          Show this help message
EOF
}

is_truthy() {
  case "$(printf '%s' "$1" | tr '[:upper:]' '[:lower:]')" in
    1|true|yes|on) return 0 ;;
    *) return 1 ;;
  esac
}

die() {
  trap '' HUP INT TERM QUIT PIPE
  printf 'orbis-install: %s\n' "$1" >&2
  exit 1
}

need_cmd() {
  command -v "$1" >/dev/null 2>&1 || die "required command '$1' not found in PATH."
}

parse_args() {
  while [ "$#" -gt 0 ]; do
    case "$1" in
      --version)
        [ "$#" -ge 2 ] || die "--version requires an argument"
        VERSION="$2"
        shift 2
        ;;
      --dir)
        [ "$#" -ge 2 ] || die "--dir requires an argument"
        INSTALL_DIR="$2"
        shift 2
        ;;
      --repo)
        [ "$#" -ge 2 ] || die "--repo requires an argument"
        REPO="$2"
        shift 2
        ;;
      --base-url)
        [ "$#" -ge 2 ] || die "--base-url requires an argument"
        BASE_URL="$2"
        shift 2
        ;;
      --dry-run)
        DRY_RUN=1
        shift
        ;;
      --install-service)
        INSTALL_SERVICE=1
        shift
        ;;
      --no-path)
        NO_PATH=1
        shift
        ;;
      -h|--help)
        usage
        exit 0
        ;;
      *)
        die "unknown option '$1' (run with --help)"
        ;;
    esac
  done

  case "$REPO" in
    */*)
      if ! printf '%s' "$REPO" | grep -Eq '^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$'; then
        die "invalid repository '$REPO'; expected owner/repo."
      fi
      ;;
    *)
      die "invalid repository '$REPO'; expected owner/repo."
      ;;
  esac
}

detect_platform() {
  os_name="$(uname -s)"
  arch_name="$(uname -m)"
  case "$os_name:$arch_name" in
    Linux:x86_64|Linux:amd64)
      printf '%s' "linux-x86_64"
      ;;
    Darwin:arm64|Darwin:aarch64)
      printf '%s' "macos-arm64"
      ;;
    Darwin:x86_64|Darwin:amd64)
      printf '%s' "macos-x86_64"
      ;;
    *)
      die "unsupported platform '${os_name}/${arch_name}'. Prebuilt archives target Linux x86_64 and macOS arm64 or x86_64. Build from source using docs/SETUP.md."
      ;;
  esac
}

download_file() {
  url="$1"
  out="$2"
  if command -v curl >/dev/null 2>&1; then
    set -- --connect-timeout "$HTTP_CONNECT_TIMEOUT_SECONDS" --max-time "$HTTP_DOWNLOAD_MAX_SECONDS" -A "orbis-installer" -o "$out" "$url"
    case "$url" in https://*) set -- --proto '=https' --proto-redir '=https' "$@" ;; esac
    curl -fsSL "$@"
  elif command -v wget >/dev/null 2>&1; then
    set -- -q --timeout="$HTTP_CONNECT_TIMEOUT_SECONDS" -U "orbis-installer" -O "$out" "$url"
    if is_truthy "$DRY_RUN"; then
      # GNU wget can update ~/.wget-hsts even when the response goes to stdout.
      case "$(wget --help 2>&1 || :)" in
        *--no-hsts*) set -- --no-hsts "$@" ;;
        *--hsts-file*) set -- --hsts-file=/dev/null "$@" ;;
      esac
    fi
    wget "$@"
  else
    die "neither 'curl' nor 'wget' is available to download files."
  fi
}

resolve_release_tag() {
  req="$1"
  if [ "$req" != "$DEFAULT_VERSION" ]; then
    case "$req" in
      v*) tag="$req" ;;
      *) tag="v$req" ;;
    esac
    if ! printf '%s' "$tag" | grep -Eq '^v[0-9]+\.[0-9]+\.[0-9]+([-.][A-Za-z0-9.]+)?$'; then
      die "invalid version '$req'; expected format like v0.1.0."
    fi
    printf '%s' "$tag"
    return 0
  fi

  latest_url="https://github.com/${REPO}/releases/latest"
  tag=""
  if command -v curl >/dev/null 2>&1 &&
    final_url="$(curl -fsSLI --proto '=https' --proto-redir '=https' -o /dev/null -w '%{url_effective}' \
      --connect-timeout "$HTTP_CONNECT_TIMEOUT_SECONDS" --max-time "$HTTP_CONNECT_TIMEOUT_SECONDS" \
      -A "orbis-installer" "$latest_url" 2>/dev/null)"; then
    tag="$(printf '%s' "$final_url" | sed -n 's|.*/releases/tag/\([^/?#]*\)$|\1|p')"
  fi

  if [ -z "$tag" ]; then
    api_url="https://api.github.com/repos/${REPO}/releases/latest"
    # Both curl -o - and wget -O - write to stdout, including during dry runs.
    if api_response="$(download_file "$api_url" - 2>/dev/null)"; then
      tag="$(printf '%s\n' "$api_response" | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' | head -n 1)"
    fi
  fi

  if [ -z "$tag" ] || ! printf '%s' "$tag" | grep -Eq '^v[0-9]+\.[0-9]+\.[0-9]+([-.][A-Za-z0-9.]+)?$'; then
    die "failed to resolve latest release tag for ${REPO}."
  fi
  printf '%s' "$tag"
}

compute_sha256() {
  file_path="$1"
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$file_path" | awk '{print tolower($1)}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$file_path" | awk '{print tolower($1)}'
  else
    die "neither 'sha256sum' nor 'shasum' is available for SHA-256 verification."
  fi
}

parse_expected_sha256() {
  checksum_file="$1"
  target_asset="$2"
  allow_bare="${3:-0}"
  awk -v target="$target_asset" -v allow_bare="$allow_bare" '
    {
      gsub(/\r$/, "")
      if (NF >= 2) {
        h = tolower($1)
        f = $2
        sub(/^\*/, "", f)
        sub(/^\.\//, "", f)
        if (length(h) == 64 && h ~ /^[0-9a-f]+$/ && f == target) {
          print h
          exit 0
        }
      } else if (NF == 1 && allow_bare == "1") {
        h = tolower($1)
        if (length(h) == 64 && h ~ /^[0-9a-f]+$/) {
          print h
          exit 0
        }
      }
    }
  ' "$checksum_file"
}

TEMP_DIR=""
STAGE_DIR=""
lock_state=free
pending_exit=0
new_files=""
rollback_files=""
committed=0

cleanup() {
  trap '' HUP INT TERM QUIT PIPE
  trap - EXIT
  status=$1
  if [ "$committed" -eq 1 ]; then
    rollback_files=""
  elif [ "$status" -eq 0 ]; then
    status=1
  fi
  restore_failed=0
  for name in $rollback_files; do
    # A rename consumes its source. An inaccessible stage proves nothing.
    if [ ! -d "$STAGE_DIR" ] || [ ! -x "$STAGE_DIR" ]; then
      restore_failed=1
      break
    fi
    [ ! -e "$STAGE_DIR/$name" ] || continue
    case " $new_files " in
      *" $name "*) rm -f "$INSTALL_DIR/$name" || restore_failed=1 ;;
      *)
        backup="$STAGE_DIR/old/$name"
        if [ -f "$backup" ] || [ -L "$backup" ]; then
          mv -f "$backup" "$INSTALL_DIR/$name" || restore_failed=1
        else
          printf 'orbis-install: missing backup for %s\n' "$name" >&2 || true
          restore_failed=1
        fi
        ;;
    esac
  done
  if [ "$restore_failed" -ne 0 ]; then
    printf 'orbis-install: rollback incomplete. Check recovery files at %s\n' "$STAGE_DIR" >&2 || true
    status=1
  elif [ -n "$STAGE_DIR" ]; then
    rm -rf "$STAGE_DIR" || status=1
  fi
  if [ "$lock_state" = held ]; then
    rmdir "$LOCK_DIR" || status=1
  fi
  if [ -n "$TEMP_DIR" ]; then
    rm -rf "$TEMP_DIR" || status=1
  fi
  exit "$status"
}
signal_exit() {
  trap '' HUP INT TERM QUIT PIPE
  # A trap can run after mkdir returns but before the shell records ownership.
  if [ "$lock_state" = acquiring ]; then
    pending_exit=$1
  else
    exit "$1"
  fi
}

validate_install_dir() {
  dir="$1"
  [ -n "$dir" ] || die "HOME is unset or empty; pass --dir <path> or set ORBIS_INSTALL_DIR."
  case "$dir" in *:*) die "invalid install dir '$dir'; must not contain ':'." ;; esac
  LC_ALL=C awk -v s="$dir" 'BEGIN { exit (s ~ /[[:cntrl:]]/) ? 1 : 0 }' || die "invalid install dir; must not contain control characters or newlines."
}
path_contains_dir() {
  target="$1"; old_ifs="${IFS:- }"; IFS=:; set -f
  for entry in ${PATH:-}; do
    if [ "$entry" = "$target" ]; then set +f; IFS="$old_ifs"; return 0; fi
  done
  set +f; IFS="$old_ifs"; return 1
}

main() {
  parse_args "$@"
  validate_install_dir "$INSTALL_DIR"
  PLATFORM="$(detect_platform)"
  LOCK_DIR="$INSTALL_DIR/.orbis-install.lock"
  lock_error="cannot acquire install lock '$LOCK_DIR'. Check for another running installer. If none is running, remove the leftover lock: rmdir '$LOCK_DIR'"
  # Fail before even looking up the latest tag. Only mkdir below grants ownership.
  if ! is_truthy "$DRY_RUN"; then
    [ ! -d "$LOCK_DIR" ] || die "$lock_error"
  fi
  TAG="$(resolve_release_tag "$VERSION")"
  ASSET_NAME="${ASSET_PREFIX}-${TAG}-${PLATFORM}.tar.gz"

  if [ -n "$BASE_URL" ]; then
    LC_ALL=C awk -v s="$BASE_URL" 'BEGIN { exit (s ~ /[[:cntrl:]]/) ? 1 : 0 }' || die "invalid --base-url; must not contain control characters or newlines."
    DOWNLOAD_BASE="$(printf '%s' "$BASE_URL" | sed 's#/$##')"
    if ! printf '%s' "$DOWNLOAD_BASE" | grep -Eq '^(https://|http://(127\.0\.0\.1|localhost|\[::1\])(:[0-9]+)?(/|$))'; then
      die "invalid --base-url '${BASE_URL}'; must use https:// (or http:// on loopback only)."
    fi
  else
    DOWNLOAD_BASE="https://github.com/${REPO}/releases/download/${TAG}"
  fi

  ASSET_URL="${DOWNLOAD_BASE}/${ASSET_NAME}"
  CHECKSUMS_URL="${DOWNLOAD_BASE}/${CHECKSUMS_FILENAME}"
  SIDECAR_URL="${DOWNLOAD_BASE}/${ASSET_NAME}.sha256"

  printf 'Orbis installer (%s)\n' "$PLATFORM"
  printf '  Repository : %s\n' "$REPO"
  printf '  Release    : %s\n' "$TAG"
  printf '  Asset      : %s\n' "$ASSET_NAME"
  printf '  Download   : %s\n' "$ASSET_URL"
  printf '  InstallDir : %s\n' "$INSTALL_DIR"

  if is_truthy "$DRY_RUN"; then
    printf 'Dry run complete; no files were downloaded or modified.\n'
    exit 0
  fi

  need_cmd tar
  need_cmd mktemp

  trap 'cleanup "$?"' EXIT
  trap 'signal_exit 129' HUP
  trap 'signal_exit 130' INT
  trap 'signal_exit 143' TERM
  trap 'signal_exit 131' QUIT
  trap 'signal_exit 141' PIPE

  TEMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/orbis-install.XXXXXXXX")"
  ARCHIVE_PATH="${TEMP_DIR}/${ASSET_NAME}"
  CHECKSUMS_PATH="${TEMP_DIR}/${CHECKSUMS_FILENAME}"
  EXTRACT_DIR="${TEMP_DIR}/extract"

  printf 'Downloading %s...\n' "$ASSET_NAME"
  download_file "$ASSET_URL" "$ARCHIVE_PATH"

  printf 'Fetching SHA-256 checksums...\n'
  EXPECTED_HASH=""
  if download_file "$CHECKSUMS_URL" "$CHECKSUMS_PATH" 2>/dev/null; then
    EXPECTED_HASH="$(parse_expected_sha256 "$CHECKSUMS_PATH" "$ASSET_NAME")"
  fi

  if [ -z "$EXPECTED_HASH" ]; then
    SIDECAR_PATH="${TEMP_DIR}/${ASSET_NAME}.sha256"
    download_file "$SIDECAR_URL" "$SIDECAR_PATH"
    EXPECTED_HASH="$(parse_expected_sha256 "$SIDECAR_PATH" "$ASSET_NAME" 1)"
  fi

  if [ "${#EXPECTED_HASH}" -ne "$SHA256_HEX_LENGTH" ]; then
    die "checksum verification failed: could not locate a valid SHA-256 hash for ${ASSET_NAME}."
  fi

  ACTUAL_HASH="$(compute_sha256 "$ARCHIVE_PATH")"
  if [ "$ACTUAL_HASH" != "$EXPECTED_HASH" ]; then
    die "SHA-256 mismatch for ${ASSET_NAME}: expected ${EXPECTED_HASH}, got ${ACTUAL_HASH}."
  fi
  printf 'SHA-256 verified: %s\n' "$ACTUAL_HASH"

  mkdir -p "$EXTRACT_DIR" "$INSTALL_DIR"
  lock_state=acquiring
  if (trap '' HUP INT TERM QUIT PIPE; mkdir "$LOCK_DIR"); then
    lock_state=held
  else
    lock_state=free
  fi
  [ "$pending_exit" -eq 0 ] || exit "$pending_exit"
  [ "$lock_state" = held ] || die "$lock_error"
  tar -xzf "$ARCHIVE_PATH" -C "$EXTRACT_DIR"

  # Stage on the destination filesystem so each promotion is a rename.
  STAGE_DIR="$(mktemp -d "$INSTALL_DIR/.orbis-install.XXXXXXXX")"
  mkdir "$STAGE_DIR/old"
  files="$REQUIRED_BINARIES"
  for bin_name in $REQUIRED_BINARIES; do
    src_bin="$(find "$EXTRACT_DIR" -type f -name "$bin_name" | head -n 1)"
    [ -n "$src_bin" ] && [ -s "$src_bin" ] || die "release archive is missing required binary '${bin_name}'."
    cp "$src_bin" "$STAGE_DIR/$bin_name"
    chmod "$BINARY_FILE_MODE" "$STAGE_DIR/$bin_name"
  done

  for doc_name in $OPTIONAL_DOCS; do
    src_doc="$(find "$EXTRACT_DIR" -type f -name "$doc_name" | head -n 1)"
    if [ -n "$src_doc" ]; then
      cp "$src_doc" "$STAGE_DIR/$doc_name"
      files="$files $doc_name"
    fi
  done

  for name in $files; do
    dest="$INSTALL_DIR/$name"
    if [ -e "$dest" ] || [ -L "$dest" ]; then
      # mv treats a directory (even through a symlink) as a container.
      if [ -d "$dest" ] || { [ ! -f "$dest" ] && [ ! -L "$dest" ]; }; then
        die "cannot replace '$dest'."
      fi
      # -R makes -P portable to BSD cp. Copy the link itself, even if dangling.
      cp -pRP "$dest" "$STAGE_DIR/old/$name"
    else
      new_files="$new_files $name"
    fi
  done

  for name in $files; do
    # Record the attempt before mv so a signal immediately after it is safe.
    rollback_files="$name $rollback_files"
    mv -f "$STAGE_DIR/$name" "$INSTALL_DIR/$name"
  done
  cli_ver="$("$INSTALL_DIR/fleet-watch" --version)" || die "installed fleet-watch --version failed."
  # Match the single line printed by fw-cli's run_version.
  if ! printf '%s\n' "$cli_ver" | awk '
    /^Fleet Watch [0-9]+\.[0-9]+\.[0-9]+([-+][[:alnum:].+-]+)? \(fleet-watch, rust, [[:alnum:]_]+\/[[:alnum:]_]+\)$/ { valid=1 }
    END { exit !(NR == 1 && valid) }
  '; then
    die "installed fleet-watch --version returned invalid output."
  fi
  committed=1

  printf '\nOrbis %s installed to %s\n' "$TAG" "$INSTALL_DIR"
  printf '  CLI    : %s\n' "$cli_ver"

  if ! is_truthy "$NO_PATH"; then
    if ! path_contains_dir "$INSTALL_DIR"; then
      case "$PLATFORM" in
        macos-*)
          printf '\nAdd this line to ~/.zshrc (zsh) or ~/.bash_profile (bash):\n'
          printf '  # Homebrew normally uses /opt/homebrew/bin on Apple Silicon or /usr/local/bin on Intel.\n'
          ;;
        *) printf '\nAdd Orbis to your PATH:\n' ;;
      esac
      quoted_dir="$(printf '%s' "$INSTALL_DIR" | sed "s/'/'\\\\''/g")"
      printf "  export PATH='%s':\"\$PATH\"\n" "$quoted_dir"
    fi
  fi

  if is_truthy "$INSTALL_SERVICE"; then
    printf 'Registering background service (fw-daemon --install-service)...\n'
    "${INSTALL_DIR}/fw-daemon" --install-service
    case "$PLATFORM" in
      macos-*) printf 'LaunchAgent registered for next login. To start now run fw-daemon --start.\n' ;;
    esac
  else
    printf '\nNext steps:\n'
    printf '  1. Start the daemon in a terminal : fw-daemon --run\n'
    printf '  2. Check health & diagnostics     : fleet-watch doctor --json\n'
    printf '  3. Optional persistent startup    : fw-daemon --install-service\n'
  fi
}

main "$@"
}
