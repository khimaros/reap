.PHONY: all build check test clean clean-build clean-intermediates clean-deps fmt lint precommit

# target less the files at the top of each release/ dir
CLEAN_INTERMEDIATES := target

all: build

build:
	cargo build

check:
	cargo check --all-targets

test: build
	cargo test
	./tests/e2e_cli.sh

# cargo's output, which `make build` makes again offline.
clean-build:
	cargo clean

# the next build compiles every crate again
clean-intermediates:
	for t in $(CLEAN_INTERMEDIATES); do [ ! -d $$t ] || { \
		find $$t -regextype posix-extended ! -type d ! -name CACHEDIR.TAG \
			\( -name '*.d' -o ! -regex "$$t/([^/]+/)?release/[^/]+" \) -delete && \
		find $$t -mindepth 1 -type d -empty -delete; } || exit 1; done

# nothing: crates live in ~/.cargo, shared with other repos.
clean-deps:

clean: clean-build clean-deps

fmt:
	cargo fmt

lint:
	cargo clippy --all-targets -- -D warnings

precommit: fmt lint check test
	@echo "precommit checks passed"
