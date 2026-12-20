# compio-dst-ws

**An interim fork of [`compio-ws`](https://crates.io/crates/compio-ws) 0.4.0. It is not for general use.**

This crate is [compio](https://github.com/compio-rs/compio)'s `compio-ws` 0.4.0, built on the `compio-dst-*` crates (compio with the hooks that deterministic simulation testing needs) instead of the upstream ones, so that a simulation build has one copy of each; its code is unchanged. It exists so that
[compio-sim](https://github.com/mattisonchao/compio-sim) and the projects that test with it can
depend on crates.io instead of git, while the hooks are proposed upstream in
[compio-rs/compio#1217](https://github.com/compio-rs/compio/issues/1217). It will stop being
published once they are released in compio.

Use `compio-ws` from crates.io instead. This crate is only meant to be pulled in by a simulation build
(`--cfg compio_sim`) of code tested with compio-sim.

The library keeps its upstream name, `compio_ws`, so code written against `compio-ws` builds against this
crate unchanged. Do not depend on both `compio-ws` and `compio-dst-ws` from one crate.

Source: the fork [mattisonchao/compio](https://github.com/mattisonchao/compio), branch
[`base-v0.19.2`](https://github.com/mattisonchao/compio/tree/base-v0.19.2): compio 0.19.2 with the
changes for simulation testing.

## License

MIT, as compio. See [LICENSE](LICENSE): Copyright (c) 2023 Berrysoft.
