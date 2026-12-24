# E2E runner: the framework's minimum Rust (laravel-rust 0.2.0 declares rust-version 1.99) plus a
# real JSON Schema validator, jq and the sqlite3 shell for the checks.
FROM rust:1.99.1
RUN apt-get update \
 && apt-get install -y --no-install-recommends python3-jsonschema procps jq sqlite3 \
 && rm -rf /var/lib/apt/lists/*
