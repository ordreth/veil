# shellcheck shell=sh
# veil's checks beyond the Rust ones. CI also runs the soaks, `nix flake check`, the oldest Rust and the release
# build (docs/testing.md): too slow for here.
if full; then
  # A real daemon in a headless sway per test. The sockets of sway need a short TMPDIR (tests/sway/mod.rs).
  run headless nix develop .#headless --command env TMPDIR=/tmp cargo test --locked --test headless -- --ignored
  run notices sh -c 't=$(mktemp) && cargo about generate about.hbs -o "$t" && diff -u THIRD-PARTY-NOTICES "$t"; r=$?; rm -f "$t"; exit $r'
fi
