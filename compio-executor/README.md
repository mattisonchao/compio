# compio-dst-executor

**An interim fork of [`compio-executor`](https://crates.io/crates/compio-executor) 0.1.4. It is not for general use.**

This crate is [compio](https://github.com/compio-rs/compio)'s `compio-executor` 0.1.4, with the hooks that deterministic simulation testing needs. It exists so that
[compio-sim](https://github.com/mattisonchao/compio-sim) and the projects that test with it can
depend on crates.io instead of git, while the hooks are proposed upstream in
[compio-rs/compio#1217](https://github.com/compio-rs/compio/issues/1217). It will stop being
published once they are released in compio.

Use `compio-executor` from crates.io instead. This crate is only meant to be pulled in by a simulation build
(`--cfg compio_sim`) of code tested with compio-sim.

The library keeps its upstream name, `compio_executor`, so code written against `compio-executor` builds against this
crate unchanged. Do not depend on both `compio-executor` and `compio-dst-executor` from one crate.

Source: the fork [mattisonchao/compio](https://github.com/mattisonchao/compio), branch
[`base-v0.19.2`](https://github.com/mattisonchao/compio/tree/base-v0.19.2): compio 0.19.2 with the
changes for simulation testing.

## License

MIT, as compio. See [LICENSE](LICENSE): Copyright (c) 2023 Berrysoft.
