# shellcheck shell=sh
run rust-fmt cargo fmt --all --check
run rust-clippy cargo clippy --workspace --all-targets --locked -- -D warnings
run rust-test cargo test --workspace --locked
if full; then
  run rust-deny cargo deny --locked check
fi
