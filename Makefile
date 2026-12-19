.PHONY: all build check test test-e2e clean clean-build clean-intermediates clean-deps fmt lint precommit bump

# target less the final binaries at the top of each debug/ or release/ dir
CLEAN_INTERMEDIATES := target
LEVEL ?= minor
VERSION ?=

all: build

build:
	cargo build

check:
	cargo check --all-targets

test-e2e: build
	./tests/e2e_cli.sh

test: build
	cargo test
	python3 tests/test_release_workflow.py
	./tests/e2e_cli.sh

# cargo's output and python caches, which `make build` makes again offline.
clean-build:
	cargo clean
	find scripts tests -type d -name __pycache__ -exec rm -rf {} + 2>/dev/null || true

# remove heavy build intermediates while keeping final debug/release binaries
clean-intermediates:
	for t in $(CLEAN_INTERMEDIATES); do [ ! -d $$t ] || { \
		find $$t -regextype posix-extended ! -type d ! -name CACHEDIR.TAG \
			\( -name '*.d' -o ! -regex "$$t/([^/]+/)?(debug|release)/[^/]+" \) -delete && \
		find $$t -mindepth 1 -type d -empty -delete; } || exit 1; done
	find scripts tests -type d -name __pycache__ -exec rm -rf {} + 2>/dev/null || true

# nothing: crates live in ~/.cargo, shared with other repos.
clean-deps:

clean: clean-build clean-deps

fmt:
	cargo fmt

lint:
	cargo clippy --all-targets -- -D warnings

precommit: fmt lint check test
	@echo "precommit checks passed"

# file-only version bump (no git mutations); defaults to LEVEL=minor.
bump:
	python3 scripts/bump.py --level "$(LEVEL)" $(if $(VERSION),--version "$(VERSION)")
