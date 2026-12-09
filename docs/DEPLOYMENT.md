# Deploying budget-tracker to Azure

Status as of 2026-12-09. The cost reasoning behind these choices is in `docs/AZURE_CONSOLIDATION.md`.

## Ready

| Piece | Where | Checked |
|---|---|---|
| Container image: `budget-server` + wasm client, `debian:trixie-slim`, tini, non-root, port 8080 | `Dockerfile`, `.dockerignore` | built locally and run against a copy of the real data |
| `.dockerignore` keeps `.env`, Terraform state and `target/` out of every build | `.dockerignore` | |
| CI builds the image to GHCR on push to `main`, then logs in to Azure with OIDC (no stored credential) and updates the Container App | `.github/workflows/ci.yml` | YAML parses; the deploy job is skipped until the Azure variables exist |
| Key Vault reads use the Container App's user-assigned identity (`AZURE_CLIENT_ID`) | `budget-infrastructure/src/auth/key_vault.rs` | unit test; live once deployed |
| Database transfer with a verified copy | `scripts/transfer-db.sh` | rehearsed into a temporary Neon branch (Postgres 18): 19 tables, migration and money total all matched |
| Database: Neon Free plan, project `lingering-snow-93393908`, AWS us-east-1, Postgres 18, branch `production` (empty until switch day) | Neon console | the image ran against a copy on a Neon branch through the pooled URL: m0018 applied, ledger correct |
| Connection URLs in Key Vault `budgettrackerprodkv`: `database-url` (pooled, for the app) and `database-url-direct` (for the transfer) | Key Vault | byte-for-byte check against Neon's values |
| Terraform: the retired Neon-on-Azure resource is gone; `DATABASE_URL` comes from the vault secret by URI; `AZURE_CLIENT_ID` is set | `infra/` | `terraform validate` |

## Decision needed before `terraform apply`

**Domain.** Passkeys (WebAuthn) and cookies need a stable host name, e.g. `budget.zachary-ernst.dev`: a CNAME and an `asuid` TXT record at Squarespace, then a managed certificate, the same way as itinerary-app.

## Terraform still to add once the domain is set

- The remaining container settings. Secrets come from Key Vault references, never as plain values:

| Setting | Value |
|---|---|
| `DATABASE_URL` | Key Vault `database-url` (wired) |
| `KEY_VAULT_URL` | the vault URI (wired) |
| `AZURE_CLIENT_ID` | the app identity's client id (wired; without it Key Vault reads fail) |
| `BUDGET_USER_EMAIL` | your account's email |
| `WEBAUTHN_RP_ID` / `WEBAUTHN_RP_ORIGIN` | the domain / `https://` + the domain |
| `PLAID_ENV`, `PLAID_TOKEN_REFS` | as in `.env` today |
| `PLAID_CLIENT_ID`, `PLAID_SECRET` | Key Vault (`plaid-client-id`, `plaid-secret`, already declared) |
| `AI_MODE`, `GEMINI_MODEL_IDS` | as in `.env` today |
| `GEMINI_API_KEY`, `FINNHUB_API_KEY` | Key Vault (new secrets) |

- Never set `LOCAL_LOGIN`, `TOTP_BYPASS`, `CSV_IMPORT_DIR`, `PORTFOLIO_CSV_DIR` or `BACKUP_DIR` in the cloud. The image already sets `SECURE_COOKIES=1`, `TZ=America/New_York` and `BACKUP_INTERVAL_SECS=0`.
- Remove the unused `app-auth-secret` and the `integrations/github` provider; the app reads neither.
- Optional: move state to a remote backend (the commented stub in `versions.tf`).

## GitHub setup (once)

1. Entra ID: an app registration with a federated credential for `repo:<owner>/budget-tracker:ref:refs/heads/main`, given the **Contributor** role on the resource group (or reuse the one rust-portfolio and itinerary-app use).
2. Repository secrets: `AZURE_CLIENT_ID`, `AZURE_TENANT_ID`, `AZURE_SUBSCRIPTION_ID`.
3. Repository variables: `CONTAINER_APP_NAME`, `RESOURCE_GROUP`. The deploy job runs only once `CONTAINER_APP_NAME` is set.
4. GHCR: make the package public, or keep it private and set `ghcr_pull_token` in Terraform.

## Moving the data (switch day)

1. Back up first: `./scripts/backup.sh`.
2. Stop the local app (port 8080). The script refuses to run while anything else is connected to `budget_prod`.
3. Dry run against the new, empty cloud database:

   ```bash
   TARGET_DATABASE_URL="$(az keyvault secret show --vault-name budgettrackerprodkv --name database-url-direct --query value -o tsv)" ./scripts/transfer-db.sh --check
   ```

4. Copy (same command without `--check`). It restores in one transaction and compares every table's row count, the last migration and the sum of all transaction amounts. Any difference exits non-zero. Use the **direct** URL for the copy: a restore holds session settings that Neon's pooler (transaction mode) does not keep.
5. Start (or restart) the Container App. On first start it applies any newer migrations (for example m0018).
6. Sign in on the cloud URL with your password and authenticator code. Passkeys registered on `localhost` do not carry over: register one again on the new domain.
7. From now on the cloud database is the only one written to. Keep `budget_prod` as a read-only fallback and do not run the local app against it: two writers would split your data.

## Notes

- The app logs `ignoring unrecognized connect parameter key=channel_binding` at start: sqlx does not implement Postgres channel binding and skips Neon's `channel_binding=require`. The connection is still TLS (`sslmode=require`) with password (SCRAM) authentication.
- Neon's Free plan suspends compute after 5 idle minutes; the first request after that waits a moment for it to wake.

## Rollback

If the cloud deploy misbehaves before you have entered anything new there, start the local app again: `budget_prod` is unchanged. Once you have written data in the cloud, copy it back with `pg_dump` before using the local app again.
