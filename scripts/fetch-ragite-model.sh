#!/usr/bin/env bash
# Fetch and place the RAGite potion-multilingual-128M model weights.
#
# RAGite 2.0 no longer stores the model files as Git LFS objects. Its
# ragite-models build script downloads the pinned Hugging Face revision and
# reads it from RAGITE_MODEL_CACHE_DIR, or from
# <ragite checkout>/target/ragite-model-cache/<model revision> when that
# variable is unset. This script downloads the real files from the pinned
# Hugging Face revision into the user cache, verifies their sha256 hashes and
# lengths, and copies them into that build cache of every Cargo checkout of
# the pinned RAGite revision, so the later build does not need the network.
#
# The weights are build inputs only; they are never committed to Hausteich.
# Run `cargo fetch --locked` first so the RAGite checkout exists.

set -euo pipefail

RAGITE_REV="0bfa840295954166ffe862181a23b9a742d716e6"
MODEL_REPO="minishlab/potion-multilingual-128M"
MODEL_REV="73908c3438cf03b6a01bcb9611d62b23d0726f08"
BASE_URL="https://huggingface.co/${MODEL_REPO}/resolve/${MODEL_REV}"

# sha256 and byte size of the pinned Hugging Face revision, matching ragite-models build.rs.
FILES=(
  "model.safetensors 14b5eb39cb4ce5666da8ad1f3dc6be4346e9b2d601c073302fa0a31bf7943397 512361560"
  "tokenizer.json 19f1909063da3cfe3bd83a782381f040dccea475f4816de11116444a73e1b6a1 18616131"
  "config.json 595e4cab2093732efd5dbe084fd5c1826b5eea693b73b4c1fd971672867d2e54 271"
)

cache_dir="${XDG_CACHE_HOME:-$HOME/.cache}/hausteich/potion-multilingual-128M"
cargo_home="${CARGO_HOME:-$HOME/.cargo}"

if command -v curl >/dev/null 2>&1; then
  downloader="curl"
elif command -v wget >/dev/null 2>&1; then
  downloader="wget"
else
  echo "fetch-ragite-model: curl or wget is required" >&2
  exit 1
fi

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{print $1}'
  else
    echo "fetch-ragite-model: sha256sum or shasum is required" >&2
    exit 1
  fi
}

file_size() {
  wc -c <"$1" | tr -d '[:space:]'
}

is_lfs_pointer() {
  head -c 40 "$1" | grep -q '^version https://git-lfs'
}

download() {
  local url="$1"
  local target="$2"
  local resume="$3"
  if [[ "$downloader" == "curl" ]]; then
    local args=(-fL --retry 5 --retry-delay 2 --retry-all-errors -o "$target")
    if [[ "$resume" == "yes" ]]; then
      args+=(-C -)
    fi
    curl "${args[@]}" "$url"
  else
    local args=(-O "$target")
    if [[ "$resume" == "yes" ]]; then
      args+=(-c)
    fi
    wget "${args[@]}" "$url"
  fi
}

ensure_file() {
  local name="$1"
  local expected_sha="$2"
  local expected_size="$3"
  local target="${cache_dir}/${name}"
  local url="${BASE_URL}/${name}"

  if [[ -f "$target" ]] && ! is_lfs_pointer "$target"; then
    local actual_size
    actual_size="$(file_size "$target")"
    if [[ "$actual_size" == "$expected_size" ]] && [[ "$(sha256_of "$target")" == "$expected_sha" ]]; then
      echo "fetch-ragite-model: reusing ${target}"
      return 0
    fi
    if [[ "$actual_size" -gt "$expected_size" ]]; then
      echo "fetch-ragite-model: ${target} is larger than expected; removing it" >&2
      rm -f "$target"
    fi
  elif [[ -f "$target" ]]; then
    echo "fetch-ragite-model: ${target} is an LFS pointer; removing it" >&2
    rm -f "$target"
  fi

  local resume="no"
  if [[ -f "$target" ]]; then
    local current_size
    current_size="$(file_size "$target")"
    if [[ "$current_size" -lt "$expected_size" ]]; then
      resume="yes"
    else
      rm -f "$target"
    fi
  fi

  echo "fetch-ragite-model: downloading ${url} -> ${target}" >&2
  download "$url" "$target" "$resume"

  if [[ ! -f "$target" ]]; then
    echo "fetch-ragite-model: download did not create ${target}" >&2
    exit 1
  fi
  local actual_size
  actual_size="$(file_size "$target")"
  if [[ "$actual_size" != "$expected_size" ]]; then
    echo "fetch-ragite-model: size mismatch for ${target}: got ${actual_size}, expected ${expected_size}" >&2
    exit 1
  fi
  local actual_sha
  actual_sha="$(sha256_of "$target")"
  if [[ "$actual_sha" != "$expected_sha" ]]; then
    echo "fetch-ragite-model: sha256 mismatch for ${target}: got ${actual_sha}, expected ${expected_sha}" >&2
    exit 1
  fi
  echo "fetch-ragite-model: verified ${target}" >&2
}

mkdir -p "$cache_dir"
for entry in "${FILES[@]}"; do
  read -r name sha size <<<"$entry"
  ensure_file "$name" "$sha" "$size"
done

shopt -s nullglob
checkout_dirs=()
for checkout in "${cargo_home}"/git/checkouts/ragite-*/*; do
  [[ -d "$checkout" ]] || continue
  base="$(basename "$checkout")"
  # Cargo normally names the directory with the short revision prefix, but a
  # full revision or another prefix length is valid too.
  if [[ "$RAGITE_REV" != "$base"* && "$base" != "$RAGITE_REV" ]]; then
    continue
  fi
  if command -v git >/dev/null 2>&1; then
    head="$(git -C "$checkout" rev-parse HEAD 2>/dev/null || true)"
    if [[ -n "$head" && "$head" != "$RAGITE_REV" ]]; then
      continue
    fi
  fi
  # RAGite 2.0 build.rs reads <checkout>/target/ragite-model-cache/<model revision>
  # unless RAGITE_MODEL_CACHE_DIR is set.
  if [[ -d "${checkout}/crates/ragite-models" ]]; then
    checkout_dirs+=("${checkout}/target/ragite-model-cache/${MODEL_REV}")
  fi
done
if ((${#checkout_dirs[@]} == 0)); then
  echo "fetch-ragite-model: no Cargo git checkout found for ragite at ${RAGITE_REV} under ${cargo_home}/git/checkouts" >&2
  echo "fetch-ragite-model: run 'cargo fetch --locked' first, then rerun this script" >&2
  exit 1
fi

for dir in "${checkout_dirs[@]}"; do
  mkdir -p "$dir"
  for entry in "${FILES[@]}"; do
    read -r name sha size <<<"$entry"
    source="${cache_dir}/${name}"
    destination="${dir}/${name}"
    cp -f "$source" "$destination"
    actual_sha="$(sha256_of "$destination")"
    if [[ "$actual_sha" != "$sha" ]]; then
      echo "fetch-ragite-model: hydrated ${destination} has sha256 ${actual_sha}, expected ${sha}" >&2
      exit 1
    fi
  done
  echo "fetch-ragite-model: hydrated ${dir}"
done
