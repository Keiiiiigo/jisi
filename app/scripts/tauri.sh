#!/bin/sh

set -eu

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
app_root=$(CDPATH= cd -- "$script_dir/.." && pwd)
repo_root=$(CDPATH= cd -- "$app_root/.." && pwd)
tauri_bin="$app_root/node_modules/.bin/tauri"

if [ ! -x "$tauri_bin" ]; then
  echo "Tauri CLI is missing from app/node_modules." >&2
  echo "Run 'npm install' in app/ before using this command." >&2
  exit 2
fi

toolchain_source="PATH"

use_toolchain_root() {
  candidate_root=$1
  candidate_cargo_home="$candidate_root/cargo"
  candidate_rustup_home="$candidate_root/rustup"

  if [ ! -x "$candidate_cargo_home/bin/cargo" ] || [ ! -x "$candidate_cargo_home/bin/rustc" ]; then
    return 1
  fi

  CARGO_HOME=$candidate_cargo_home
  RUSTUP_HOME=$candidate_rustup_home
  PATH="$candidate_cargo_home/bin:$PATH"
  export CARGO_HOME RUSTUP_HOME PATH
  toolchain_source=$candidate_root
}

if ! command -v cargo >/dev/null 2>&1 || ! command -v rustc >/dev/null 2>&1; then
  if [ -n "${WORKBENCH_TOOLCHAIN_ROOT:-}" ]; then
    if ! use_toolchain_root "$WORKBENCH_TOOLCHAIN_ROOT"; then
      echo "WORKBENCH_TOOLCHAIN_ROOT is invalid: expected cargo/bin/cargo and cargo/bin/rustc." >&2
      exit 2
    fi
  elif use_toolchain_root "$app_root/.tooling"; then
    :
  elif use_toolchain_root "$repo_root/scratch/product-experiments/e1-tauri2-offline-shell/.tooling"; then
    :
  else
    echo "No usable Rust toolchain was found for the Tauri command." >&2
    echo "Provide a project-local toolchain at app/.tooling/{cargo,rustup}," >&2
    echo "or set WORKBENCH_TOOLCHAIN_ROOT to the same directory layout." >&2
    echo "See app/README.md#rust-工具链解析 for the supported layout." >&2
    exit 2
  fi
fi

if ! cargo --version >/dev/null 2>&1 || ! rustc --version >/dev/null 2>&1; then
  echo "Rust toolchain was found but cargo/rustc could not run (source: $toolchain_source)." >&2
  exit 2
fi

cd "$app_root"

# Dev runs use a separate identifier so they never open the real App Data
# of the installed com.jisi.workbench app.
if [ "${1:-}" = "dev" ]; then
  shift
  exec "$tauri_bin" dev --config "$app_root/src-tauri/tauri.dev.conf.json" "$@"
fi

exec "$tauri_bin" "$@"
