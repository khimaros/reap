.PHONY: all build build-debug check fmt lint test test-e2e precommit bump release media clean clean-build clean-intermediates clean-deps

# target less the final binaries at the top of each release/ dir
CLEAN_INTERMEDIATES := target
LEVEL ?= minor
VERSION ?=

all: build

build:
	cargo build --release

build-debug:
	cargo build

check:
	cargo check --all-targets

fmt:
	cargo fmt

lint:
	cargo clippy --all-targets -- -D warnings

test: build
	cargo test
	python3 tests/test_release_workflow.py

test-e2e: build
	REAP=./target/release/reap ./tests/e2e_cli.sh

precommit: fmt lint check test test-e2e
	@echo "precommit checks passed"

# file-only version bump (no git mutations); defaults to LEVEL=minor.
bump:
	python3 scripts/bump.py --level "$(LEVEL)" $(if $(VERSION),--version "$(VERSION)")

# deterministic offline CLI hero capture into docs/media/hero.png.
media: build
	python3 scripts/capture_media.py

# forge-portable local release packaging into dist/ with SHA256SUMS.
release: build
	@ver="$$(python3 -c 'import tomllib; print(tomllib.load(open("Cargo.toml", "rb"))["package"]["version"])')"; \
	arch="$$(uname -m)"; \
	case "$$arch" in \
		x86_64|amd64) target="x86_64-unknown-linux-gnu" ;; \
		aarch64|arm64) target="aarch64-unknown-linux-gnu" ;; \
		*) target="$$arch-unknown-linux-gnu" ;; \
	esac; \
	name="reap-v$${ver}-$${target}"; \
	rm -rf dist && mkdir -p dist; \
	cp target/release/reap "dist/$${name}"; \
	strip "dist/$${name}"; \
	(cd dist && LC_ALL=C sha256sum reap-* > SHA256SUMS); \
	echo "packaged dist/$${name} and dist/SHA256SUMS"

# cargo's output, dist/, and python caches, which `make build` makes again offline.
clean-build:
	cargo clean
	rm -rf dist
	find scripts tests -type d -name __pycache__ -exec rm -rf {} + 2>/dev/null || true

# remove debug artifacts and heavy intermediates while keeping final release binaries
clean-intermediates:
	for t in $(CLEAN_INTERMEDIATES); do [ ! -d $$t ] || { \
		find $$t -regextype posix-extended ! -type d ! -name CACHEDIR.TAG \
			\( -name '*.d' -o ! -regex "$$t/([^/]+/)?release/[^/]+" \) -delete && \
		find $$t -mindepth 1 -type d -empty -delete; } || exit 1; done
	find scripts tests -type d -name __pycache__ -exec rm -rf {} + 2>/dev/null || true

# nothing: crates live in ~/.cargo, shared with other repos.
clean-deps:

clean: clean-build clean-deps
