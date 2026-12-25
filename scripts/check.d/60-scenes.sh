# shellcheck shell=sh
# The `scenes` feature, off by default: the steps above do not compile it.
run scenes-clippy cargo clippy --workspace --all-targets --features scenes --locked -- -D warnings
run scenes-test cargo test --workspace --features scenes --locked
