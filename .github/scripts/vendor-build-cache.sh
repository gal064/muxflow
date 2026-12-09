#!/usr/bin/env bash
# Keeps the build output of the patched crates in vendor/ across CI runs.
#
# Swatinem/rust-cache saves the build output of registry crates only: it drops
# every crate whose manifest is inside the repository, and the vendor/ patches
# are. Without this, every run rebuilds them and the GPUI stack built on them.
#
#   save     After a build. Archives the vendor crates' output into $STORE, a
#            directory rust-cache saves through `cache-directories`.
#   restore  After rust-cache restores, before the build. Unpacks the archive,
#            if one was made from the same vendor/ sources, and dates those
#            sources to before it so that cargo takes the output as fresh.
#
# The archive is named by a hash of vendor/'s tracked contents, so an archive
# is only ever applied to the sources that produced it. Cargo's own fingerprints
# still cover the toolchain, flags, features and dependencies.
set -euo pipefail

mode=${1:?usage: vendor-build-cache.sh save|restore}
repo=$(git rev-parse --show-toplevel)
store=${VENDOR_BUILD_STORE:?VENDOR_BUILD_STORE must name the cached directory}
# VENDOR_BUILD_PROFILE names the profile directory: debug, or release for the
# macOS package build (release.yml, ci-full.yml).
profile_dir=${CARGO_TARGET_DIR:-$repo/target}/${VENDOR_BUILD_PROFILE:-debug}
# A checkout dates every file to now. Any fixed time before the archived output
# was built will do.
pinned_mtime=946684800 # 2000-01-01

cd "$repo"
digest=$(git ls-files -s vendor | git hash-object --stdin)
archive=$store/vendor-build-$digest.tar

# Entry names in target/debug: `.fingerprint/` and `build/` use the package
# name, `deps/` the library target name. Both end in a 16-digit hash.
names() {
  cargo metadata --locked --format-version 1 |
    jq -r --arg vendor "$repo/vendor/" '
      .packages[] | select(.manifest_path | startswith($vendor))
      | "pkg \(.name)",
        (.targets[] | select(.kind | index("lib") or index("proc-macro")) | "lib \(.name | gsub("-"; "_"))")'
}

entries() {
  local kind name pattern=""
  while read -r kind name; do
    if [ "$kind" = pkg ]; then
      pattern+="|(\\.fingerprint|build)/$name-[0-9a-f]{16}"
    else
      pattern+="|deps/(lib)?$name-[0-9a-f]{16}\\..*"
    fi
  done < <(names)
  pattern="^(${pattern#|})\$"
  local entry
  for entry in .fingerprint/* build/* deps/*; do
    if [[ $entry =~ $pattern ]]; then echo "$entry"; fi
  done
}

case $mode in
  save)
    [ -f "$archive" ] && { echo "vendor build archive $digest is already stored"; exit 0; }
    mkdir -p "$store"
    list=$(mktemp)
    (cd "$profile_dir" && entries) > "$list"
    if [ ! -s "$list" ]; then
      echo "::warning::no vendor build output under $profile_dir to keep"
      exit 0
    fi
    rm -f "$store"/vendor-build-*.tar
    tar -C "$profile_dir" -cf "$archive" -T "$list"
    echo "kept $(wc -l < "$list") vendor build entries ($(du -h "$archive" | cut -f1)) as $digest"
    ;;
  restore)
    if [ ! -f "$archive" ]; then
      echo "no vendor build archive for $digest; vendor/ builds from source"
      exit 0
    fi
    mkdir -p "$profile_dir"
    tar -C "$profile_dir" -xpf "$archive"
    git ls-files -z vendor | perl -0 -ne "chomp; utime $pinned_mtime, $pinned_mtime, \$_ or die \"\$_: \$!\""
    echo "restored the vendor build output for $digest"
    ;;
  *)
    echo "usage: vendor-build-cache.sh save|restore" >&2
    exit 2
    ;;
esac
