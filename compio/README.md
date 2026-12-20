# compio-dst

**An interim fork of [`compio`](https://crates.io/crates/compio) 0.20.0-beta.2. It is not for general use.**

This crate is [compio](https://github.com/compio-rs/compio)'s `compio` 0.20.0-beta.2 with the hooks that
deterministic simulation testing needs. It exists so that
[compio-sim](https://github.com/mattisonchao/compio-sim) and the projects that test with it can
depend on crates.io instead of git, while the hooks are proposed upstream in
[compio-rs/compio#1217](https://github.com/compio-rs/compio/issues/1217). It will stop being
published once they are released in compio.

Use `compio` from crates.io instead. This crate is only meant to be pulled in by a simulation build
(`--cfg compio_sim`) of code tested with compio-sim.

The library keeps its upstream name, `compio`, so code written against `compio` builds against this
crate unchanged. Do not depend on both `compio` and `compio-dst` from one crate.

Source: [`dst-publish-v0.20.0-beta.2`](https://github.com/mattisonchao/compio/tree/dst-publish-v0.20.0-beta.2)
of the fork [mattisonchao/compio](https://github.com/mattisonchao/compio).

## License

MIT, as compio. See [LICENSE](LICENSE): Copyright (c) 2023 Berrysoft.

## Differences from `compio`

Besides the hooks, `compio-dst` leaves out the optional crates that are not needed to test with
compio-sim and that would otherwise pull the upstream `compio-driver` and `compio-runtime` into
the same build: the features `actor`, `compat*`, `dispatcher`, `process`, `term`, `ws` and
`ws-connect` do not exist here. `compio-buf`, `compio-log`, `compio-signal` and
`compio-tls` are the upstream releases.
