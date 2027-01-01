# enterprise coin flip

microservice that flips a coin using actual quantum math (via IonQ Forte) or local simulation.

### features
- **real quantum circuits** powered by IonQ iff you want to go 100% quantum, with an affine typestate qubit (`Qubit<Ground>` -> `Qubit<Superposition>` -> `CoinOutcome`) enforcing no-cloning at compile time
- **enterprise security** backed by asymmetric federated OIDC (`EdDSA` + `RS256` JWKS, Okta Workforce + Auth0 B2B) or the 35-round [`sha257sum`](https://sha257sum.website) break-glass algorithm
- **tamper-evident audit ledger & signed receipts** with SHA-256 hash-chained tables (`GET /ledger/verify`), signed flip receipts (`POST /verify-receipt`), and optional commit-reveal nonces (`X-Client-Nonce`)
- **scim 2.0 & governance** for workday joiner/mover/leaver provisioning, $25.79 chargebacks, and quarterly access reviews ([`docs/IAM_ARCHITECTURE.md`](docs/IAM_ARCHITECTURE.md))
- **zero unsafe & pure-rust crypto** (`forbid(unsafe_code)`, rustls + `ed25519-dalek` / `rsa`, zero OpenSSL) with a compile-time SOC 2 compliance matrix (`GET /meta/compliance-matrix`) and OpenAPI spec ([`docs/openapi.yaml`](docs/openapi.yaml))

### get started
run the server:
```bash
cargo run
```

flip a coin (requires credentials):
```bash
curl -X POST http://localhost:8080/flip -u ceo:111111111111111111111
```

or mint an oidc bearer token first if basic auth feels beneath your title:
```bash
TOKEN=$(curl -s -X POST http://localhost:8080/oauth2/token \
  -H "Content-Type: application/json" \
  -d '{"persona": "executive"}' | jq -r .access_token)
curl -X POST http://localhost:8080/flip -H "Authorization: Bearer $TOKEN"
```

or inspect the compile-time soc 2 compliance matrix and memory-safety attestation:
```bash
curl http://localhost:8080/meta/compliance-matrix | jq
```

see [`docs/howto.md`](docs/howto.md) for docker, cloud run deployment, opentofu/terraform provisioning, and local ci.
