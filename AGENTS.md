# AGENTS.md

How to work in this repository. [README.md](README.md) says how to use tot and
[SPEC.md](SPEC.md) defines the language; read whichever covers what you are changing before you
change it. This file holds what neither says: how the repository fits together, what has to
stay true, and what to run.

## What this is

tot is a deliberately small config language: JSON's data model with the punctuation removed.
Whitespace-delimited `key value` pairs, bare keys, quoted strings. Every JSON document is
already valid tot, and a tot document converts to JSON, YAML, and TOML.

| | |
|---|---|
| `src/`, `tests/` | `tot`, the library crate. The repository root is its package. |
| `cli/` | `tot-cli`, the binary `tot` |
| `examples/` | sample documents, which are also test fixtures and the playground's samples |
| `site/` | [totlang.dev](https://totlang.dev), built with Astro and pnpm |
| `site/wasm/` | `tot-wasm`, the playground's bridge into the library. Not in the cargo workspace. |

README's [Layout](README.md#layout) maps `src/` file by file.

## Small on purpose

What tot leaves out is the product. Treat the design goals at the top of SPEC.md as
constraints on every change:

- **The default answer to a language feature is no.** No dates, anchors, tags, includes,
  interpolation, implicit typing, or significant whitespace, and no proposal to add them.
- **The data language does not change to serve tooling.** Composition lives in the CLI
  (`merge`, `set`) and in `.tott` templates, which build to plain tot. A template has seven
  forms and no way to define an eighth.
- **Refuse rather than guess.** A duplicate key is an error, not last-wins. A flag that does
  not apply is an error, not a no-op. New behaviour follows the same rule.
- **An unanswered design question means the feature stays out.** Schema enumerations and raw
  strings are absent because nobody has a good spelling yet. Do not settle one in passing
  while implementing something else.

Stop and ask before changing any of these: the grammar or lexical rules, the set of template
forms, the canonical form `tot fmt` writes, exit codes, the public library API, or the
dependency list. If the change goes ahead, SPEC.md records the reasoning and the alternatives
that lost, the way it does for everything already there.

## Commands

The gate. CI sets `RUSTFLAGS=-D warnings`, so a warning anywhere fails it.

```bash
cargo test --workspace --all-features
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo fmt --all --check
```

`--all-features` is required: `serde`, `yaml`, and `toml` are off by default, and tests behind
a feature that is off compile to nothing and pass.

To run the CLI from source: `cargo run -q -p tot-cli -- check --strict examples/config.tot`.
A bare `cargo build` or `cargo run` at the root builds only the library.

Some changes need more than the gate, because no `--workspace` command reaches them:

| If you touched | Also run |
|---|---|
| a `#[cfg(feature = …)]`, `convert.rs`, `yaml.rs`, `toml.rs`, `serde/` | `cargo clippy -p tot --all-targets --no-default-features -- -D warnings`, then again with `--features serde`, `--features yaml`, `--features toml`; and `cargo test -p tot --features yaml`, `cargo test -p tot --features toml` |
| the library's public API | `cargo test --manifest-path site/wasm/Cargo.toml` and `cargo check --manifest-path site/wasm/Cargo.toml --target wasm32-unknown-unknown` |
| a doc comment | `cargo doc -p tot --all-features --no-deps` with `RUSTDOCFLAGS=-D warnings` |
| `examples/` | the four steps of the `examples` job in [ci.yml](.github/workflows/ci.yml) |
| a new file at the root, or anything under `src/`, `tests/`, `examples/` | `cargo package --list -p tot` (see [Housekeeping](#housekeeping)) |
| `site/` | `pnpm check` and `pnpm build`, from `site/` |

Why `-p tot`: `tot-cli` depends on the library with `yaml` and `toml` on, and cargo unifies
features across a build, so every `--workspace` command compiles both converters in. Only
`-p tot` builds the library with a feature off.

The MSRV is Rust 1.88, declared in all three manifests and checked by CI's `msrv` job. A local
toolchain is usually newer, so a std API stabilized after 1.88 compiles here and fails there.
Check when a call is recent before using it.

The `examples` job uses shell globs. PowerShell does not expand those for native programs, so
on Windows name the files.

## What the code keeps true

- **The library has no dependencies by default**, and `tot-cli` has none beyond the library.
  Argument parsing in `cli/src/main.rs` is written by hand for that reason. Do not add a crate
  to either without asking.
- **The library does no I/O.** `(import …)` goes through the `Imports` trait, and the
  filesystem side lives in `cli/src/build.rs`.
- **The CLI has no converters of its own.** `tot to` and `tot from` call `tot::yaml` and
  `tot::toml`, and so does the playground, so the three cannot disagree. Logic belongs in the
  library. The CLI is arguments, files, and exit codes.
- **Every JSON document parses, byte for byte.** Any lexer or parser change is checked against
  that first.
- **Formatting preserves the value and is idempotent.** Formatter tests go through the `f`
  helper in `tests/format.rs`, which asserts both on every fixture. Use it for new ones.
- **One predicate decides whether a key can be bare:** `can_be_bare` in `src/lex.rs`. Every
  emitter asks it. Do not write a second copy of the rule.
- **`.tot` and `.tott` are the same code.** The dialects differ in whether parens are
  delimiters and in nothing else. A fix to numbers, strings, or diagnostics lands in both or
  it is not finished.
- **One walk decides what parses.** `tot fmt` and `tot check` ask the same `Parser` in
  `src/parse.rs` that `parse` uses, through a sink that keeps nothing, so what one accepts the
  other reads. Do not write a second checker to save the work. A token holds no text, and
  `cook` in `src/lex.rs` is the one place a string's value is read from the source.
- **Errors carry a span, and diagnostics point at the cause.** A missing value is reported
  against its key, never as an unexpected EOF. A location in a message is a real `tot get`
  path.
- **Key order is preserved** through parsing, merging, setting, and every conversion.
- **What tot writes, tot can read back.** The parser stops at `MAX_DEPTH`, so anything that puts
  one value inside another asks `nesting` in `src/value.rs` first: `Path::set`, a template
  build, `serde::to_string`. A new way to build a deeper value checks the same way.
- **YAML is written by `src/yaml.rs`, not by the YAML crate.** A string is left bare only when
  no version of YAML could read it as anything else, and the crate's own emitter only knows
  YAML 1.2. Do not route output back through it.
- **Exit codes are a contract:** `0` ok, `1` the input did not answer the request, `2` the
  invocation or the filesystem was wrong.
- **Canonical output is LF with no byte-order mark.** [.gitattributes](.gitattributes) pins
  the tree to LF so `fmt --check` can pass on Windows. A new text file type gets a line there.

## Tests

There are no unit tests inside `src/`. Library tests are integration tests in `tests/`, one
file per area, against the public API. `cli/tests/cli.rs` runs the real binary and asserts
on stdout, stderr, and the exit code, with `run` / `run_in` and a self-cleaning `TempDir`.

A bug fix comes with a test that fails without the fix. Run it against the unfixed code to
confirm that it does.

`examples/` is under test: `service.tott` must still build `service.tot`, `config.tot` must
match `config.schema.tot`, and all of it must be canonical and pass `check --strict`. The
playground reads the same files at build time, so editing one changes the site.

## Docs move with behaviour

SPEC.md is normative and README.md is the user guide. The site renders them as `/spec` and
`/docs`, so they are the documentation and there is no second copy to update. A change in
behaviour is not done until every place that states the old behaviour is fixed:

- SPEC.md, for anything about the language, canonical form, or CLI semantics
- README.md, including its CLI table and library examples
- `HELP` in `cli/src/main.rs`, which restates the CLI, schema, and template rules
- `examples/`, if the syntax or a schema or template feature changed
- `site/wasm/src/lib.rs`, if the playground exposes the thing that changed
- `site/src/lib/tot-highlight.mjs`, if the lexical rules changed. It is the site's own
  tokenizer for tot, and the one place those rules are restated outside Rust.

Both markdown files have to read correctly on GitHub and on the site. Keep links relative; the
site rewrites them.

Comments and commit messages here explain why: what would go wrong otherwise, and which
alternative was rejected. Match that, and do not add comments that restate the code.

## Site

- **The deployed site lags the repository.** Do not read totlang.dev to learn current
  behaviour. The working tree is the reference.
- **Deployment does not happen from here.** `pnpm build` produces `site/dist/` and that is
  where this repository's part ends. Do not try to deploy.
- **pnpm, not npm.** An `npm install` writes a second lockfile that drifts.
- `pnpm build` needs `wasm-pack` and the `wasm32-unknown-unknown` target. `site/src/wasm/` is
  generated and ignored.
- The version shown on the site is read from the root `Cargo.toml` at build time.

[site/README.md](site/README.md) has the rest, including why the builds pass `--force`.

## Versions and releases

`tot` and `tot-cli` share one version. A bump touches the root `Cargo.toml`, `cli/Cargo.toml`
twice (its own version and its requirement on `tot`, or path builds stop resolving), both
lockfiles (`Cargo.lock` and `site/wasm/Cargo.lock`), and README's install snippets.
`site/wasm` and `site/package.json` keep their own `0.1.0` on purpose.

Pushing a `v*` tag runs [release.yml](.github/workflows/release.yml), which builds and
publishes binaries. Never tag, push a tag, or run `cargo publish` unless asked to. A release
cannot be taken back.

## Housekeeping

- **Everything at the root ships to crates.io unless `exclude` in `Cargo.toml` names it**, and
  CI's `package` job fails on a file it does not expect. A new root file goes in `exclude`, as
  this one does. `src/`, `tests/`, and `examples/` ship whole, so leave no scratch files there.
- **Commit subjects are plain sentences** that say what is now true or what was added, with no
  type prefix: "A converter refusing a document is exit 1, not 2", "Add tot merge". The body
  says what was wrong, why this fix and not another, and how it was verified.
