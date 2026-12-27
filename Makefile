PYTHON ?= python3
CELL ?= $(if $(wildcard .local/bin/cell),.local/bin/cell,cell)
CELL_VERSION := 0.13.0
APP := apps/th-server
WASM := wasm32-wasip2
RELEASE_BUILD = $(PYTHON) "$(CURDIR)/scripts/release_build.py"

.PHONY: verify architecture fmt fmt-check check test build build-cli build-server cell-check dev smoke pack

verify: architecture fmt-check check test build

architecture:
	$(PYTHON) scripts/check_architecture.py --write-report target/architecture/module-graph.json

fmt:
	cargo fmt --all

fmt-check:
	cargo fmt --all -- --check

check:
	cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
	cargo clippy --locked -p th-server --lib --target $(WASM) -- -D warnings

test:
	$(PYTHON) -IB -m unittest discover -s scripts/tests
	$(PYTHON) -IB -m unittest discover -s skills/peer-review/tests
	$(PYTHON) -IB -m unittest discover -s skills/independent-check/tests
	cargo test --locked --workspace --all-targets --all-features

build: build-cli build-server

build-cli:
	$(RELEASE_BUILD) cargo build --locked --release -p th

build-server:
	cd $(APP) && $(RELEASE_BUILD) cargo build --locked --release --lib --target $(WASM)

cell-check:
	@actual=$$("$(CELL)" --version) && [ "$$actual" = "cell $(CELL_VERSION)" ] || { \
		echo "Expected cell $(CELL_VERSION) at $(CELL), got '$$actual'. See README.md or set CELL=/path/to/cell." >&2; exit 1; \
	}; echo "$$actual ($(CELL))"

dev: cell-check
	"$(CELL)" dev --manifest-dir $(APP)

smoke: cell-check
	"$(CELL)" invoke --manifest-dir $(APP) --wait-ready-ms 120000 --expect-status 200 /health
	"$(CELL)" invoke --manifest-dir $(APP) --expect-status 405 -X POST /health
	"$(CELL)" invoke --manifest-dir $(APP) --expect-status 404 /unknown
	"$(CELL)" invoke --manifest-dir $(APP) --expect-status 200 --mcp team_harness_health

pack: cell-check
	$(RELEASE_BUILD) "$(CELL)" pack --manifest-dir $(APP)

.PHONY: package-cli integration

package-cli: build-cli
	$(PYTHON) -B scripts/package_cli.py

integration:
	cargo build --locked -p th
	cargo test --locked -p th-server cli_to_service -- --ignored --nocapture
