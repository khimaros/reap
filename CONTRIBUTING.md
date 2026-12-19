# CONTRIBUTING

## product requirements

always acknowledge product requirements in [REQUIREMENTS.md](REQUIREMENTS.md).
it is never okay to regress on these in a release.

## development workflow

the roadmap is in [ROADMAP.md](ROADMAP.md). before starting a task, add it to
the roadmap; mark it done when complete. update [DESIGN.md](DESIGN.md) after
architectural changes and [README.md](README.md) after user-visible changes.

keep the code maintainable by constantly refactoring. define reusable values as
constants at the top of the file that uses them, or in a shared module.

## build

    make

## test

end-to-end integration tests are preferred over unit tests. the suite lives in
`tests/e2e_cli.sh` and runs the real binary against a local http server, so it
needs `python3` and no network access.

    make test
    make test-e2e

## before committing

    make precommit

this runs `cargo fmt`, `cargo clippy -D warnings`, `cargo check`, and the e2e
tests.

## clean

    make clean-build    # cargo output
    make clean-intermediates  # cargo output but the release binaries
    make clean-deps     # nothing yet: crates live in ~/.cargo
    make clean          # both

## style

comments and command-line output are lowercase, except acronyms or emphasis. no
emdashes. prefer fewer lines without being cryptic; remove dead code. comments
explain "why", not "what". keep functions small and pure where practical, and
keep dependencies to a minimum.
