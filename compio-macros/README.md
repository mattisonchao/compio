# compio-dst-macros

**An interim fork of [`compio-macros`](https://crates.io/crates/compio-macros) 0.2.1. It is not for general use.**

This crate is [compio](https://github.com/compio-rs/compio)'s `compio-macros` 0.2.1, changed so that its attributes also work with the `compio-dst-*` crates: the interim fork of compio with the hooks that deterministic simulation testing needs. It exists so that
[compio-sim](https://github.com/mattisonchao/compio-sim) and the projects that test with it can
depend on crates.io instead of git, while the hooks are proposed upstream in
[compio-rs/compio#1217](https://github.com/compio-rs/compio/issues/1217). It will stop being
published once they are released in compio.

Use `compio-macros` from crates.io instead. This crate is only meant to be pulled in by a simulation build
(`--cfg compio_sim`) of code tested with compio-sim.

The library keeps its upstream name, `compio_macros`, so code written against `compio-macros` builds against this
crate unchanged. Do not depend on both `compio-macros` and `compio-dst-macros` from one crate.

Source: the fork [mattisonchao/compio](https://github.com/mattisonchao/compio), branch
[`base-v0.19.2`](https://github.com/mattisonchao/compio/tree/base-v0.19.2): compio 0.19.2 with the
changes for simulation testing.

The only change: besides `compio-runtime`, `compio-driver` and `compio`, `#[compio::main]` and
`#[compio::test]` also find `compio-dst-runtime`, `compio-dst-driver` and `compio-dst`.

## License

MIT, as compio. See [LICENSE](LICENSE): Copyright (c) 2023 Berrysoft.
