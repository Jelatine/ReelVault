.PHONY: install native native-test dev backend frontend test lint build docker package clean

VERSION ?= $(shell cd backend && uv run --quiet python -c "import reelvault; print(reelvault.__version__)" 2>/dev/null)

install:
	cd backend && uv sync
	cd frontend && npm ci

native:
	cd native && uvx maturin==1.16.0 build --locked --release -i ../backend/.venv/bin/python
	uv pip install --python backend/.venv/bin/python --reinstall --no-index --find-links native/target/wheels reelvault-native==0.1.0

native-test: native
	cd backend && .venv/bin/python -c 'import reelvault_native' && .venv/bin/pytest -q tests/test_timing.py tests/test_media_server.py
	cd backend && .venv/bin/python -m benchmarks.native_timing

# Backend on :34123 and Vite dev server (proxying /api) on :5173
dev:
	@trap 'kill 0' INT; \
	(cd backend && REELVAULT_DATA_DIR=../data uv run python -m reelvault) & \
	(cd frontend && npm run dev) & \
	wait

test:
	cd backend && uv run pytest
	cd frontend && npm test

lint:
	cd backend && uv run ruff check . && uv run ruff format --check . && uv run mypy reelvault
	cd frontend && npm run lint && npm run typecheck

build:
	cd frontend && npm run build
	rm -rf backend/reelvault/static && cp -r frontend/dist backend/reelvault/static

docker:
	docker build -t reelvault:dev .

# Release archive for Ubuntu installs: dist/reelvault-<version>.tar.gz
package: build
	rm -rf dist/reelvault-$(VERSION) && mkdir -p dist/reelvault-$(VERSION)/backend
	cp -r backend/reelvault backend/pyproject.toml backend/uv.lock backend/.python-version dist/reelvault-$(VERSION)/backend/
	mkdir -p dist/reelvault-$(VERSION)/native
	cp -r native/src native/Cargo.toml native/Cargo.lock native/pyproject.toml dist/reelvault-$(VERSION)/native/
	mkdir -p dist/reelvault-$(VERSION)/vision
	cp vision/pyproject.toml vision/uv.lock vision/Dockerfile vision/compose.yml vision/compose.faces.yml vision/README.md vision/.dockerignore dist/reelvault-$(VERSION)/vision/
	cp -r vision/reelvault_vision dist/reelvault-$(VERSION)/vision/
	cp -r deploy README.md LICENSE docker-compose.yml dist/reelvault-$(VERSION)/
	find dist/reelvault-$(VERSION) -name __pycache__ -type d -prune -exec rm -rf {} +
	find dist/reelvault-$(VERSION) -name '._*' -delete
	COPYFILE_DISABLE=1 tar -C dist -czf dist/reelvault-$(VERSION).tar.gz reelvault-$(VERSION)
	cd dist && shasum -a 256 reelvault-$(VERSION).tar.gz > reelvault-$(VERSION).tar.gz.sha256

clean:
	rm -rf dist frontend/dist backend/reelvault/static
