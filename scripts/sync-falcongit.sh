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
#   scripts/sync-falcongit.sh --check [ref]   only compares: exit 1 if src/git differs from it
#
# After a copy it prints the public items of the engine that appeared or disappeared, the
# NextIDE files that use the engine (to re-check) and where they use what disappeared, and the
# crates the engine needs that Cargo.toml lacks.
# Then: cargo build && cargo test, fix what the update changed in the glue, commit.
set -euo pipefail
cd "$(dirname "$0")/.."
check=false
if [ "${1:-}" = "--check" ]; then
  check=true
  shift
fi
ref="${1:-}"
url="https://github.com/loicdelaunay/FalconGit"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
if [ -n "${FALCONGIT_DIR:-}" ]; then
  src="$FALCONGIT_DIR"
  [ -z "$ref" ] || git -C "$src" checkout --quiet "$ref"
else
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

if $check; then
  if diff -r -q -x UPSTREAM "$src/src/git" src/git; then
    echo "src/git is identical to FalconGit $version ($commit)."
    exit 0
  fi
  echo "src/git differs from FalconGit $version ($commit): it must not be edited here." >&2
  exit 1
fi

# "file kind name" for every public item of the engine.
public_items() {
  (cd "$1" && grep -rnoE '^\s*pub (async )?(fn|struct|enum|trait|type|const|static|mod) [A-Za-z_][A-Za-z_0-9]*' --include='*.rs' . \
    | sed -E 's#^\./##; s#:[0-9]+:\s*pub (async )?# #' | sort -u)
}
public_items src/git > "$tmp/before"

# A plain copy (files FalconGit removed go away here too); UPSTREAM records the version.
find src/git -mindepth 1 ! -name UPSTREAM -delete
cp -R "$src"/src/git/. src/git/
cat > src/git/UPSTREAM <<INFO
repository: $url
version: $version
commit: $commit
INFO
public_items src/git > "$tmp/after"

echo "src/git is now FalconGit $version ($commit)."
[ -z "$old" ] || [ "$old" = "$commit" ] || echo "Previous: $old"
echo
echo "Public items added:"
comm -13 "$tmp/before" "$tmp/after" | sed 's/^/  + /'
echo "Public items removed (the glue must stop using them):"
comm -23 "$tmp/before" "$tmp/after" | sed 's/^/  - /'
glue=$(grep -rlE 'crate::git(::|;|\b)' src --include='*.rs' | grep -v '^src/git/' | sort)
echo
echo "NextIDE files that use the engine (re-check them):"
echo "$glue" | sed 's/^/  /'
removed=$(comm -23 "$tmp/before" "$tmp/after" | awk '{print $3}' | sort -u)
for name in $removed; do
  uses=$(echo "$glue" | xargs grep -nw "$name" 2>/dev/null || true)
  [ -z "$uses" ] || { echo "Uses of the removed $name:"; echo "$uses" | sed 's/^/  /'; }
done

# Crates the engine refers to that Cargo.toml does not list.
deps=$(awk '/^\[/ { d = ($0 ~ /dependencies\]/) } d && /^[A-Za-z0-9_-]+ *=/ { sub(/ *=.*/, ""); print }' Cargo.toml | tr '-' '_' | sort -u)
modules=$(find src/git -name '*.rs' -exec basename {} .rs \; | sort -u)
used=$(grep -rhoE '(^|[^:A-Za-z0-9_])[a-z_][a-z0-9_]*::' src/git --include='*.rs' | sed -E 's/^[^a-z_]*//; s/::$//' | sort -u)
missing=""
for crate in $used; do
  case "$crate" in std|core|alloc|crate|super|self|u8|u16|u32|u64|u128|usize|i8|i16|i32|i64|i128|isize|f32|f64|bool|char|str) continue ;; esac
  echo "$modules" | grep -qx "$crate" && continue
  echo "$deps" | grep -qx "$crate" && continue
  # Paths inside a crate (git2::build, base64::engine…) start with a lower-case module too.
  grep -rqE "use $crate(::|;)|\b$crate::[A-Za-z]" src/git --include='*.rs' || continue
  grep -rqE "^use (std|super|crate|git2|anyhow)::[^;]*\b$crate\b" src/git --include='*.rs' && continue
  missing="$missing $crate"
done
echo
if [ -n "$missing" ]; then
  echo "Names used like crates but missing from Cargo.toml (check them):$missing"
else
  echo "Every crate the engine uses is in Cargo.toml."
fi
echo
git status --short src/git
