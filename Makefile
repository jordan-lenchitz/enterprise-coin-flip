IAAC ?= $(shell command -v tofu 2>/dev/null || echo terraform)
COMPOSE := docker compose -f infra/docker-compose.yml

# Pinned CI tool images (shared between local `make ci` and GitHub Actions)
COVERAGE_MIN ?= 90
CI_IMAGE := enterprise-coin-flip:ci
POSTGRES_IMAGE := public.ecr.aws/docker/library/postgres:16
TRIVY_IMAGE := ghcr.io/aquasecurity/trivy@sha256:6c905f47039ccead7e05e9c452b9a880e02d5a410d7eb6b70fa71fd9f7f54a36
HADOLINT_IMAGE := ghcr.io/hadolint/hadolint:v2.12.0-alpine
VACUUM_IMAGE := dshanley/vacuum@sha256:36547d5f56870940afddfb29122146c88e0308a338fd2d8bdb40602ff8ca922a
OPENTOFU_IMAGE := ghcr.io/opentofu/opentofu:1.9.0
ACTIONLINT_IMAGE := rhysd/actionlint:1.7.7
SHELLCHECK_IMAGE := koalaman/shellcheck:v0.10.0

.PHONY: run test bench security-scan db-up db-down db-migrate \
        infra-init infra-fmt infra-validate infra-plan infra-apply infra-destroy \
        ci ci-pull ci-hygiene ci-fmt ci-clippy ci-doc ci-deny ci-hadolint ci-openapi ci-infra \
        ci-test ci-bench ci-docker-build ci-hardening ci-trivy-fs ci-trivy-image ci-e2e

db-up:
	$(COMPOSE) up -d postgres

db-down:
	$(COMPOSE) down

db-migrate:
	$(COMPOSE) exec postgres psql -U admin -d coinflip -f /docker-entrypoint-initdb.d/init.sql

run:
	$(COMPOSE) up --build

test:
	cargo test --workspace

bench:
	cargo bench --bench perf

security-scan: ci-trivy-fs

infra-init:
	$(IAAC) -chdir=infra init

infra-fmt:
	$(IAAC) -chdir=infra fmt -recursive

infra-validate:
	$(IAAC) -chdir=infra validate

infra-plan:
	$(IAAC) -chdir=infra plan

infra-apply:
	$(IAAC) -chdir=infra apply

infra-destroy:
	$(IAAC) -chdir=infra destroy

# ---------------------------------------------------------------------------
# Local CI Parity Targets (identical to .github/workflows/test.yml)
# ---------------------------------------------------------------------------

ci-pull:
	docker pull $(POSTGRES_IMAGE)
	docker pull $(TRIVY_IMAGE)
	docker pull $(HADOLINT_IMAGE)
	docker pull $(VACUUM_IMAGE)
	docker pull $(OPENTOFU_IMAGE)
	docker pull $(ACTIONLINT_IMAGE)
	docker pull $(SHELLCHECK_IMAGE)

ci-hygiene:
	docker run --rm -v "$(CURDIR):/repo:ro" -w /repo $(ACTIONLINT_IMAGE)
	docker run --rm -v "$(CURDIR):/repo:ro" -w /repo $(SHELLCHECK_IMAGE) .github/scripts/*.sh

ci-fmt:
	cargo fmt --all -- --check

ci-clippy:
	cargo clippy --workspace --all-targets -- -D warnings

ci-doc:
	RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps

ci-deny:
	cargo deny check advisories bans licenses sources

ci-hadolint:
	docker run --rm -i $(HADOLINT_IMAGE) hadolint - < Dockerfile

ci-openapi:
	docker run --rm -v "$(CURDIR):/spec:ro" $(VACUUM_IMAGE) lint --fail-severity error /spec/docs/openapi.yaml

ci-infra:
	docker run --rm -v "$(CURDIR)/infra:/infra" -w /infra $(OPENTOFU_IMAGE) fmt -check -recursive
	docker run --rm -v "$(CURDIR)/infra:/infra" -w /infra $(OPENTOFU_IMAGE) init -backend=false
	docker run --rm -v "$(CURDIR)/infra:/infra" -w /infra $(OPENTOFU_IMAGE) validate

ci-test:
	@echo "==> Starting ephemeral Postgres 16 for workspace tests"
	@CID=$$(docker run -d --rm \
		-e POSTGRES_USER=admin \
		-e POSTGRES_PASSWORD=password \
		-e POSTGRES_DB=coinflip \
		-p 127.0.0.1:15432:5432 \
		$(POSTGRES_IMAGE)); \
	trap 'docker stop "$$CID" >/dev/null 2>&1 || true' EXIT; \
	for i in $$(seq 1 30); do \
		if docker exec "$$CID" pg_isready -U admin -d coinflip >/dev/null 2>&1; then break; fi; \
		sleep 1; \
	done; \
	DATABASE_URL="postgresql://admin:password@127.0.0.1:15432/coinflip?sslmode=disable" cargo llvm-cov --workspace --lib --bins --tests --summary-only --fail-under-lines $(COVERAGE_MIN) && \
	cargo test --workspace --doc && \
	cargo test --bench perf -- --test

ci-bench:
	cargo bench --bench perf -- --warm-up-time 1 --measurement-time 2 --sample-size 10

ci-docker-build:
	docker build -t $(CI_IMAGE) .

ci-hardening:
	./.github/scripts/hardening-check.sh $(CI_IMAGE)

ci-trivy-fs:
	docker run --rm -v "$(CURDIR):/repo:ro" $(TRIVY_IMAGE) fs \
		--scanners vuln,misconfig,secret \
		--severity HIGH,CRITICAL \
		--skip-dirs target \
		--exit-code 1 \
		/repo

ci-trivy-image:
	docker run --rm \
		-v /var/run/docker.sock:/var/run/docker.sock:ro \
		$(TRIVY_IMAGE) image \
		--severity HIGH,CRITICAL \
		--ignore-unfixed \
		--exit-code 1 \
		$(CI_IMAGE)
	docker run --rm \
		-v /var/run/docker.sock:/var/run/docker.sock:ro \
		-v "$(CURDIR):/out" \
		$(TRIVY_IMAGE) image \
		--format cyclonedx \
		--output /out/sbom.cdx.json \
		$(CI_IMAGE)

ci-e2e:
	./.github/scripts/e2e-smoke.sh $(CI_IMAGE)

ci: ci-hygiene ci-fmt ci-clippy ci-doc ci-deny ci-hadolint ci-openapi ci-infra ci-test ci-trivy-fs ci-docker-build ci-hardening ci-trivy-image ci-e2e
	@echo "==> ALL LOCAL CI GATES PASSED (100%)"
