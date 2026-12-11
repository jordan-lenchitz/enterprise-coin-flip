IAAC ?= $(shell command -v tofu 2>/dev/null || echo terraform)
TRIVY_IMAGE := ghcr.io/aquasecurity/trivy@sha256:6c905f47039ccead7e05e9c452b9a880e02d5a410d7eb6b70fa71fd9f7f54a36

.PHONY: run test bench security-scan db-up db-down db-migrate infra-init infra-fmt infra-validate infra-plan infra-apply infra-destroy

db-up:
	docker compose up -d postgres

db-down:
	docker compose down

db-migrate:
	docker compose exec postgres psql -U admin -d coinflip -f /docker-entrypoint-initdb.d/init.sql

run:
	docker compose up --build

test:
	cargo test

bench:
	cargo bench --bench perf

security-scan:
	docker run --rm -v "$(CURDIR):/repo:ro" $(TRIVY_IMAGE) fs \
		--scanners vuln,misconfig,secret \
		--severity HIGH,CRITICAL \
		--skip-dirs target \
		--exit-code 1 \
		/repo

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
