# howto

deployment, container, infrastructure, and local ci instructions for `enterprise-coin-flip`.

## local development

postgresql is required (`DATABASE_URL`). the service automatically initializes its database schema (`src/db/init.sql`) on startup.

start postgres only and run the rust binary locally:
```bash
make db-up
DATABASE_URL=postgresql://admin:password@localhost:5432/coinflip cargo run
```

or run the full stack (app + postgres) via docker compose:
```bash
make run
# equivalent to: docker compose -f infra/docker-compose.yml up --build
```

## docker

build and run the hardened pure-rust container (non-root UID 10001, zero `libssl3`):
```bash
docker build -t quantum-flip .
docker run -p 8080:8080 \
  -e DATABASE_URL="postgres://user:pass@host:5432/db" \
  quantum-flip
```

## google cloud run

deploy directly from source:
```bash
gcloud run deploy quantum-coin-flip \
  --source . \
  --region us-central1 \
  --allow-unauthenticated \
  --memory 512Mi \
  --port 8080 \
  --set-env-vars="IONQ_API_KEY=TODO,DATABASE_URL=postgres://user:pass@host:5432/db"
```

> **Note**: PostgreSQL is required for this service and `DATABASE_URL` must be provided and accessible from Cloud Run to avoid crashing on startup.

## infrastructure (opentofu / terraform)

declarative provisioning (gcp cloud run v2, cloud sql postgresql 16, secret manager, artifact registry, okta, and auth0) lives in [`infra/`](../infra/) and works with both **OpenTofu** (`tofu`) and **Terraform** (`terraform`):

```bash
cp infra/terraform.tfvars.example infra/terraform.tfvars
# edit infra/terraform.tfvars with your GCP project_id and container_image

make infra-init
make infra-plan
make infra-apply
```

## testing & local ci

```bash
make test       # workspace tests
make bench      # criterion benchmarks
make ci         # full local parity with .github/workflows/test.yml
```

## further reading

- [`docs/IAM_ARCHITECTURE.md`](IAM_ARCHITECTURE.md) — OIDC/JWKS, SCIM 2.0, CAB/tail-risk policy, and hash-chained audit ledger details
- [`docs/openapi.yaml`](openapi.yaml) — OpenAPI 3.0.3 specification
