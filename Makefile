.PHONY: install dev test lint build docker package clean

VERSION ?= $(shell sed -n 's/^version = "\([^"]*\)"/\1/p' server/Cargo.toml | head -n 1)

install:
	cd server && cargo fetch --locked
	cd frontend && npm ci --no-audit

# Rust server on :34123 and Vite dev server (proxying /api) on :5173
dev:
	@trap 'kill 0' INT; \
	(cd server && REELVAULT_DATA_DIR=../data REELVAULT_STATIC_DIR=../frontend/dist cargo run) & \
	(cd frontend && npm run dev) & \
	wait

test:
	cd server && cargo test
	cd frontend && npm test

lint:
	cd server && cargo fmt --check && cargo clippy --all-targets -- -D warnings
	cd frontend && npm run lint && npm run i18n:check && npm run typecheck

build:
	cd frontend && npm run build
	cd server && cargo build --release

docker:
	docker build -t reelvault:dev .

# Self-contained release archive: single compiled binary + frontend static + bundled CJK font
package: build
	rm -rf dist/reelvault-$(VERSION) && mkdir -p dist/reelvault-$(VERSION)
	cp server/target/release/reelvault dist/reelvault-$(VERSION)/reelvault
	cp -r frontend/dist dist/reelvault-$(VERSION)/static
	cp -r server/resources dist/reelvault-$(VERSION)/resources
	cp -r deploy README.md LICENSE docker-compose.yml dist/reelvault-$(VERSION)/
	find dist/reelvault-$(VERSION) -name '._*' -delete
	COPYFILE_DISABLE=1 tar -C dist -czf dist/reelvault-$(VERSION).tar.gz reelvault-$(VERSION)
	cd dist && shasum -a 256 reelvault-$(VERSION).tar.gz > reelvault-$(VERSION).tar.gz.sha256

clean:
	rm -rf dist frontend/dist server/target
