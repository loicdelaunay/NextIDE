#!/usr/bin/env bash
# Updates the Git engine NextIDE shares with FalconGit (https://github.com/loicdelaunay/FalconGit).
#
# src/git/ is FalconGit's src/git/ copied as it is: nothing in it is edited here, so an update
# is a copy. What NextIDE adds (its Git window, its glue) lives in src/core/gitbridge.rs and
# src/ui/git*.rs and uses only the public items of src/git/.
#
#   scripts/sync-falcongit.sh            the latest commit of FalconGit's default branch
#   scripts/sync-falcongit.sh v0.4.0     a tag, a branch or a commit
#   FALCONGIT_DIR=../FalconGit scripts/sync-falcongit.sh   from a local checkout (no network)
#
# Then: cargo build && cargo test, fix what the update changed in the glue, commit.
set -euo pipefail
cd "$(dirname "$0")/.."
ref="${1:-}"
url="https://github.com/loicdelaunay/FalconGit"
tmp=""
if [ -n "${FALCONGIT_DIR:-}" ]; then
  src="$FALCONGIT_DIR"
  [ -z "$ref" ] || git -C "$src" checkout --quiet "$ref"
else
  tmp="$(mktemp -d)"
  trap 'rm -rf "$tmp"' EXIT
  if [ -n "$ref" ]; then
    git clone --quiet --depth 1 --branch "$ref" "$url" "$tmp/falcongit" 2>/dev/null || {
      git clone --quiet "$url" "$tmp/falcongit"
      git -C "$tmp/falcongit" checkout --quiet "$ref"
    }
  else
    git clone --quiet --depth 1 "$url" "$tmp/falcongit"
  fi
  src="$tmp/falcongit"
fi
[ -d "$src/src/git" ] || { echo "No src/git in $src" >&2; exit 1; }
commit="$(git -C "$src" rev-parse HEAD)"
version="$(sed -n 's/^version = "\(.*\)"/\1/p' "$src/Cargo.toml" | head -1)"
old="$(sed -n 's/^commit: //p' src/git/UPSTREAM 2>/dev/null || true)"

# Files FalconGit removed go away here too.
find src/git -maxdepth 1 -name '*.rs' -delete
cp "$src"/src/git/*.rs src/git/
cat > src/git/UPSTREAM <<INFO
repository: $url
version: $version
commit: $commit
INFO

echo "src/git is now FalconGit $version ($commit)."
[ -z "$old" ] || [ "$old" = "$commit" ] || echo "Previous: $old"
echo "Crates the engine uses (compare with Cargo.toml):"
grep -rhoE '\b[a-z_0-9]+::' src/git/*.rs | sort -u | grep -vE '^(std|core|crate|super|self|git2)::' | tr '\n' ' '; echo
git status --short src/git
