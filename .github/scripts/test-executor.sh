#!/usr/bin/env bash
set -ex

cargo miri test \
    -p compio-executor \
    --test executor

cargo miri test \
    -p compio-executor \
    --features console \
    --test executor \
    --test console

# The scheduler and task-group hooks only exist with this cfg.
RUSTFLAGS="--cfg compio_sim" \
cargo miri test \
    -p compio-executor \
    --test executor

RUSTFLAGS="--cfg loom" \
LOOM_LOCATION=1 \
LOOM_LOG=info,compio_executor=trace \
cargo nextest run \
    --profile loom \
    --features enable_log \
    -p compio-executor
