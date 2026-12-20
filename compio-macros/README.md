# compio-dst-macros

**An interim fork of [`compio-macros`](https://crates.io/crates/compio-macros) 0.2.2. It is not for general use.**

This crate is [compio](https://github.com/compio-rs/compio)'s `compio-macros` 0.2.2, changed so
that its attributes also work with the `compio-dst-*` crates: the interim fork of compio with the
hooks that deterministic simulation testing needs. It exists so that
[compio-sim](https://github.com/mattisonchao/compio-sim) and the projects that test with it can
depend on crates.io instead of git, while the hooks are proposed upstream in
[compio-rs/compio#1217](https://github.com/compio-rs/compio/issues/1217). It will stop being
published once they are released in compio.

Use `compio-macros` from crates.io instead. This crate is only meant to be pulled in by a
simulation build (`--cfg compio_sim`) of code tested with compio-sim, through `compio-dst`.

The only change: besides `compio-runtime`, `compio-driver` and `compio`, `#[compio::main]` and
`#[compio::test]` also find `compio-dst-runtime`, `compio-dst-driver` and `compio-dst`. The
library keeps its upstream name, `compio_macros`. Do not depend on both `compio-macros` and
`compio-dst-macros` from one crate.

Source: [`dst-publish-v0.20.0-beta.2`](https://github.com/mattisonchao/compio/tree/dst-publish-v0.20.0-beta.2)
of the fork [mattisonchao/compio](https://github.com/mattisonchao/compio).

## License

MIT, as compio. See [LICENSE](LICENSE): Copyright (c) 2023 Berrysoft.
