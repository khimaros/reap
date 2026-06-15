.PHONY: all build check test clean fmt lint precommit

all: build

build:
	cargo build

check:
	cargo check --all-targets

test: build
	cargo test
	./tests/e2e_cli.sh

clean:
	cargo clean

fmt:
	cargo fmt

lint:
	cargo clippy --all-targets -- -D warnings

precommit: fmt lint check test
	@echo "precommit checks passed"
