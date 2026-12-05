set shell := ["bash", "-eu", "-o", "pipefail", "-c"]

# Run checks using tools/agentic/gate.sh to enforce deadlines and locks.
fmt:
    cargo fmt --all -- --check

lint:
    cargo clippy --locked --workspace --all-targets --jobs 4 -- -D warnings

test:
    cargo test --locked --workspace --all-targets --jobs 4
    cargo test --locked --workspace --doc --jobs 4

doc:
    RUSTDOCFLAGS="-D warnings" cargo doc --locked --workspace --no-deps --jobs 4

deny:
    cargo deny --locked check

build-release:
    cargo build --locked --workspace --release --jobs 4

gate: fmt lint test doc deny build-release
