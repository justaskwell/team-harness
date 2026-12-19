PYTHON ?= python3
CELL ?= $(if $(wildcard .local/bin/cell),.local/bin/cell,cell)
CELL_VERSION := 0.9.0
APP := server/apps/team-harness
WASM := wasm32-wasip2

.PHONY: verify architecture fmt fmt-check check test build cell-check dev smoke pack

verify: architecture fmt-check check test build

architecture:
	$(PYTHON) server/scripts/check_architecture.py --write-report target/architecture/module-graph.json

fmt:
	cd cli && cargo fmt --all
	cd server && cargo fmt --all

fmt-check:
	cd cli && cargo fmt --all -- --check
	cd server && cargo fmt --all -- --check

check:
	cd cli && cargo clippy --locked --all-targets --all-features -- -D warnings
	cd server && cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
	cd server && cargo clippy --locked --workspace --lib --target $(WASM) -- -D warnings

test:
	cd cli && cargo test --locked --all-targets --all-features
	cd server && cargo test --locked --workspace --all-targets --all-features

build:
	cd cli && cargo build --locked --release
	cd server && cargo build --locked --release --workspace --target $(WASM)

cell-check:
	@actual=$$("$(CELL)" --version) && [ "$$actual" = "cell $(CELL_VERSION)" ] || { \
		echo "Expected cell $(CELL_VERSION) at $(CELL), got '$$actual'. See DEV.md or set CELL=/path/to/cell." >&2; exit 1; \
	}; echo "$$actual ($(CELL))"

dev: cell-check
	"$(CELL)" dev --manifest-dir $(APP)

smoke: cell-check
	"$(CELL)" invoke --manifest-dir $(APP) --wait-ready-ms 120000 --expect-status 200 /health
	"$(CELL)" invoke --manifest-dir $(APP) --expect-status 405 -X POST /health
	"$(CELL)" invoke --manifest-dir $(APP) --expect-status 404 /unknown
	"$(CELL)" invoke --manifest-dir $(APP) --expect-status 200 --mcp team_harness_health

pack: cell-check
	"$(CELL)" pack --manifest-dir $(APP)
