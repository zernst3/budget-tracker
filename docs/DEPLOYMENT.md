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

## Still to do (as of 2026-12-09, after the first deploy)

Deployed and running: the image is in GHCR (public); the app, its environment and its log workspace exist; the data was copied to Neon (19 tables, 395 transactions, money total matched); migrations m0018 and m0019 ran on first start. The local database `budget_prod` is now a read-only fallback: do not run the local app against it.

1. **DNS at Squarespace** for `zachary-ernst.dev`:

   | Type | Host | Value |
   |---|---|---|
   | CNAME | `budget` | `budget-tracker-prod-app.happymoss-757262ce.eastus.azurecontainerapps.io` |
   | TXT | `asuid.budget` | `8F13A9F2CEFA9530D3D6219BC5C95DFFEDC577DA6AF6EC8628FEC53A09F69EAF` |

2. **Second apply** with `custom_domain_dns_ready = true` once both records resolve (binds the domain, issues the managed certificate).
3. **First sign-in** at https://budget.zachary-ernst.dev: email `zach@local.dev`, password, emailed code. Then add a passkey on each device under **Settings → Passkeys**.
4. **Plaid tokens and the switch:** tokens via `scripts/plaid-link.sh` (`docs/PLAID_TOKEN_RUNBOOK.md`). Then set `plaid_enabled = true`, `plaid_environment = "production"` and `plaid_token_refs` in `infra/terraform.tfvars`, apply, and follow `docs/PLAID_SWITCH_RUNBOOK.md`.
5. **CI deploys:** the deploy job is skipped until GitHub can sign in to Azure (see "GitHub setup" below). Until then, a release is `az containerapp update -g budget-tracker-prod-rg -n budget-tracker-prod-app --image ghcr.io/zernst3/budget-tracker:<commit sha>`.
6. **Cloud database backups:** `scripts/backup.sh` only backs up the local database. It also defaults to the container name `budget-local-pg`, but the local database runs in `budget-prod-db`, so pass `PG_DOCKER_CONTAINER=budget-prod-db` or fix the default. A scheduled dump of the Neon database is not set up yet.
7. **Sibling repos:** `rust-portfolio` and `itinerary-app` each have one local commit on `main` (they read the Mailgun key from the shared vault; already applied). Pushing `main` there starts their deploy workflows, which is harmless but not needed.
8. **Later:** one remote Terraform state for all four repos, one shared GitHub OIDC app, removing a passkey (no button yet), moving the Gemini key (same as itinerary's) to the shared vault, and the portfolio review redesign (`docs/PORTFOLIO_REVIEW_REDESIGN.md`).

## Going live at budget.zachary-ernst.dev

Terraform (`infra/`) now sets every container setting: `DATABASE_URL` and Plaid's credentials by Key Vault reference, `AZURE_CLIENT_ID`, `BUDGET_USER_EMAIL`, `WEBAUTHN_RP_ID` / `WEBAUTHN_RP_ORIGIN` for the domain, `LOGIN_CODE_EMAILS` / `MAILGUN_DOMAIN` / `MAILGUN_KEY_VAULT_URL`, `PLAID_ENV`, `PLAID_TOKEN_REFS`, and, when `amazon_email_forwarder` is set, `AMAZON_EMAIL_FORWARDER` / `AMAZON_EMAIL_ACCOUNT_ID` for forwarded Amazon emails (`docs/AMAZON_EMAIL_INGEST.md`; signing key `mailgun-webhook-signing-key` in the shared vault). `AI_MODE` stays unset, so Gemini and Finnhub keys are read from Key Vault (`gemini-api-key`, `finnhub-api-key`). The plan against the live state adds 3 resources (log workspace, Container Apps environment, app) and changes nothing that exists.

1. **The image exists in GHCR**: merge to `main` so CI pushes `ghcr.io/zernst3/budget-tracker:latest`, and make the package public (or set `ghcr_pull_token`).
2. **Secrets in the vault** (values never printed; `database-url` and `database-url-direct` are already there): `plaid-client-id`, `plaid-secret`, `gemini-api-key`, `finnhub-api-key`, `mailgun-api-key` (a Mailgun sending key for `mg.zachary-ernst.dev`; see "Signing in" below).
3. **`infra/terraform.tfvars`** (gitignored): `azure_subscription_id`, `azure_tenant_id`, `budget_user_email`, `login_code_emails` (the mailboxes you can pick from at sign-in; already set in the main checkout's `infra/terraform.tfvars`); later `plaid_enabled = true`, `plaid_environment = "production"`, `plaid_token_refs`.
4. **First apply**, then read the two DNS records: `terraform output dns_records` and `terraform output -raw custom_domain_verification_id`.
5. **At Squarespace DNS** for zachary-ernst.dev add:
   - CNAME `budget` → the app's `*.azurecontainerapps.io` FQDN
   - TXT `asuid.budget` → the verification id
6. **Second apply** with `custom_domain_dns_ready = true`. It runs `az containerapp hostname add` and `hostname bind --validation-method CNAME`, which issues the free managed certificate (a few minutes).
7. Open https://budget.zachary-ernst.dev. Never sign in through the `*.azurecontainerapps.io` address: passkeys are bound to the domain.

Never set `LOCAL_LOGIN`, `TOTP_BYPASS`, `LOGIN_CODE_DEV_FILE`, `CSV_IMPORT_DIR`, `PORTFOLIO_CSV_DIR` or `BACKUP_DIR` in the cloud. The image already sets `SECURE_COOKIES=1`, `TZ=America/New_York` and `BACKUP_INTERVAL_SECS=0`. Optional later: move state to a remote backend (the commented stub in `versions.tf`).

## Signing in

Two steps, then you stay signed in for 24 hours from that moment (activity does not extend it):

1. **Who you are**: your passkey (Face ID / Touch ID), or your password.
2. **A 6-digit code** emailed from `budget@mg.zachary-ernst.dev` to the address you pick from `login_code_emails` (shown partly masked; with one address it is sent straight away), through Mailgun (`MAILGUN_DOMAIN`). The key is the secret `mailgun-api-key` in the shared vault from the `shared-infra` repo (`mailgun_key_vault_url`, default `https://kvsharedupp3t9.vault.azure.net/`); the budget vault does not hold it. There is no authenticator-app fallback: if Mailgun is down, nobody can sign in until it recovers.

A code works once, for 10 minutes; only the newest one counts; a new one can be sent once a minute. Five wrong codes end the attempt and step 1 must be repeated. Codes are stored only as Argon2 hashes (table `login_challenges`, migration m0019) and are never logged. A deployed container refuses to start without `LOGIN_CODE_EMAILS` and `MAILGUN_DOMAIN`.

Locally, `LOGIN_CODE_DEV_FILE=/path/to/file` writes each code to that file (mode 0600) instead of emailing it; the server refuses to start with it in a deployed container.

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
6. Sign in on the cloud URL with your password, then the emailed code. Then add a passkey under **Settings → Passkeys** on each device: passkeys registered on `localhost` do not carry over to the new domain.
7. From now on the cloud database is the only one written to. Keep `budget_prod` as a read-only fallback and do not run the local app against it: two writers would split your data.

## Notes

- The app logs `ignoring unrecognized connect parameter key=channel_binding` at start: sqlx does not implement Postgres channel binding and skips Neon's `channel_binding=require`. The connection is still TLS (`sslmode=require`) with password (SCRAM) authentication.
- Neon's Free plan suspends compute after 5 idle minutes; the first request after that waits a moment for it to wake.

## Rollback

If the cloud deploy misbehaves before you have entered anything new there, start the local app again: `budget_prod` is unchanged. Once you have written data in the cloud, copy it back with `pg_dump` before using the local app again.
