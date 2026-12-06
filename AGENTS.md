# Working on Hermes

Hermes is a Pandora client for the Linux desktop, in Rust with GTK 4, libadwaita and GStreamer. Start with `README.md`.

## Principles

These come before everything else.

- **Simple and minimal.** The least code and the fewest dependencies that do the job. Nothing for a need that is not there yet. If a change can delete code, it should.
- **Say it once.** One place for each rule, text and type. Look for the helper that exists before writing one.
- **Elegant.** One clean way through, not a patch on a patch. Leave no mess: no stray files or half-built work.
- **Honest.** Say only what you checked, and how. "Not verified" is an answer; a guess written as a fact is not. Report what failed and what you left out.
- **Plain.** Short, clear, everyday words, in comments, messages and documentation alike.

## Commands

- `make check` is what a change has to pass: formatting, clippy without warnings, and the tests.
- A factory run also breaks the lines you changed, one at a time, and fails when no test notices (`cargo mutants`, set up in `.cargo/mutants.toml`). So a test must fail when the behaviour it is about breaks: test what the change does, not that the code runs. More tests do not help; a test that would catch the break does.
- `make run` starts the application; `make install` puts it in `~/.local`.

## Rules

- A decision goes in a function that can be tested without a window, a network or audio (see `recovery` in `src/player.rs`), and comes with a test.
- GStreamer, the window, the tray and MPRIS have no automated tests: say in the pull request what you tried by hand, and what you did not.
- The README's "Testing status" and "TODO" are kept true: update them in the change that makes them false.
