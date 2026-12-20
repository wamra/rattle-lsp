# Contributing

## Build and test

No Rust toolchain is needed on the host: `scripts/cargo.sh` runs cargo in a
Docker image.

```sh
scripts/cargo.sh build --workspace
scripts/cargo.sh test --workspace
```

The tests need no network. The corpus tests are skipped unless `RATTLE_CORPUS`
points at a checkout of the upstream Rattle repository; `scripts/fetch-corpus.sh`
fetches the pinned commit. `scripts/ci-local.sh` runs the whole gate: format,
lint, tests, the six cross builds, and a run of the binary on macOS, Linux and
Windows. See "Development" in the README.

## Pull requests

- Keep a change small and focused, with a test for new behavior.
- A parser change must keep the corpus numbers: every valid upstream file
  parses without an error, every tree is lossless, and the upstream parser
  tests agree.
- A rename change must keep the rule that a rename is refused unless every use
  is found. Add a test for the refusal as well as for the edit.
- The server starts no program and uses no network. Keep it that way.
- Commit messages: a plain imperative summary line.
- No attribution trailers or sign-off lines are required, and there is no DCO or
  CLA. By contributing you agree that your work is released under the
  Apache-2.0 license in `LICENSE`.
