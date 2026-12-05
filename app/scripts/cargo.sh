#!/bin/sh

set -eu

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
app_root=$(CDPATH= cd -- "$script_dir/.." && pwd)
repo_root=$(CDPATH= cd -- "$app_root/.." && pwd)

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
    echo "No usable project Rust toolchain was found." >&2
    exit 2
  fi
fi

cd "$app_root/src-tauri"
exec cargo "$@"
