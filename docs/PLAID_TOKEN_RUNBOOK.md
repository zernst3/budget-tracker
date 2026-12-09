# Plaid Trial & Token Management Runbook (`budget-tracker`)

> **Core Security & Quota Rule (`BUDGET-PLAID-TOKEN-VAULT-1`):**
> `budget-tracker` **never** stores raw Plaid `access_token`s in PostgreSQL and **never** auto-creates Production Items.
> You generate each `access_token` deliberately outside the app, back it up immediately in **two** secure stores (**Azure Key Vault** + your **password manager**), and register only the **secret reference name** in `budget-tracker`.

---

## Why This Procedure Exists

1. **Plaid Trial Plan Cap (10 Production Items, Cumulative):**
   - Available to new US/Canada Plaid teams created on or after **April 15, 2026** (`https://dashboard.plaid.com/signup`, choose *"Personal use"*).
   - Includes **Transactions**, **Balance**, and **Investments** (plus Refresh) at **\$0** for up to **10 Production Items**.
   - **Removing an Item (`/item/remove`) does NOT refund a slot.** Every fresh link in Production permanently consumes 1 of your 10 slots.
   - **Upgrading to Pay-as-you-go is permanent** (cannot revert to Trial) and starts per-Item monthly billing on subscription products like `Investments`.
2. **Access Tokens Never Expire on Their Own:**
   - A Plaid `access_token` remains valid until `/item/remove` is called.
   - Storing tokens in **Azure Key Vault** + your **password manager** means a local DB wipe, server rebuild, or migration costs **0** Trial Items.
3. **Never Keep Tokens and `PLAID_SECRET` Only in One File:**
   - Anyone with `PLAID_CLIENT_ID` + `PLAID_SECRET` + `access_token` can read that account's data.
   - In production, `budget-tracker` reads both from **Azure Key Vault** via Managed Identity (`KEY_VAULT_URL`), never from git or plaintext DB columns.

---

## Phase 1: Sandbox Testing (0 Production Items Used)

Always verify code changes against **Plaid Sandbox** (`https://sandbox.plaid.com`) first. Sandbox Items are unlimited and free.

### 1.1 Create Your Plaid Account & Get Sandbox Keys
1. Sign up for a **new** team at <https://dashboard.plaid.com/signup> (select US/Canada, personal use).
2. Open **Developers → Keys** (<https://dashboard.plaid.com/developers/keys>) and copy:
   - `client_id`
   - **Sandbox** `secret` *(do NOT copy the Production secret yet)*
3. Add to your local `.env` (never committed):
   ```bash
   PLAID_ENV=sandbox
   PLAID_CLIENT_ID=<your-client-id>
   PLAID_SECRET=<your-sandbox-secret>
   ```

### 1.2 Generate Sandbox Access Tokens (Zero UI Needed)
Run these two `curl` pairs in your terminal to mint **one banking Sandbox token** (`transactions`) and **one brokerage Sandbox token** (`investments`):

```bash
# 1) Create a Sandbox Banking public_token (Chase/BofA-like test institution ins_109508)
curl -s -X POST https://sandbox.plaid.com/sandbox/public_token/create \
  -H 'Content-Type: application/json' \
  -d "{
    \"client_id\": \"$PLAID_CLIENT_ID\",
    \"secret\": \"$PLAID_SECRET\",
    \"institution_id\": \"ins_109508\",
    \"initial_products\": [\"transactions\"]
  }"

# 2) Exchange public_token -> access_token (save the returned access_token + item_id)
curl -s -X POST https://sandbox.plaid.com/item/public_token/exchange \
  -H 'Content-Type: application/json' \
  -d "{
    \"client_id\": \"$PLAID_CLIENT_ID\",
    \"secret\": \"$PLAID_SECRET\",
    \"public_token\": \"<PUBLIC_TOKEN_FROM_STEP_1>\"
  }"
```

Repeat with `"initial_products": ["investments"]` to get a second Sandbox `access_token` for holdings testing.

### 1.3 Store Sandbox Tokens Locally & Test End-to-End
1. Store the Sandbox tokens in your local `.env` (for `EnvSecretVault` in local dev) OR in a dev Azure Key Vault:
   - `SANDBOX_ACCESS_BANK=access-sandbox-...`
   - `SANDBOX_ACCESS_BROKERAGE=access-sandbox-...`
   - `PLAID_TOKEN_REFS=sandbox-bank:transactions:sandbox-access-bank,sandbox-brokerage:investments:sandbox-access-brokerage`
   - Leave `PLAID_MODE` unset (`mock` swaps in the fake API and vault). The local env vault maps a secret name to `UPPER_SNAKE_CASE` and refuses names starting with `plaid-`, so Production `plaid-access-*` names only ever resolve from Key Vault.
2. Run the sync inside `budget-tracker` and verify:
   - Banking transactions land in `/pending` with correct sign convention (negative = expense, positive = inflow) and are 100% deduplicated on re-sync.
   - Checking/savings balances update `cash_balances` (`Personal Cash` + `Net Worth`).
   - Investment holdings (`is_cash_equivalent == false`) replace that account's positions (the same per-account upsert a holdings CSV uses) with exact ticker, shares, and cost basis, and the account becomes Plaid-managed (holdings CSVs for it are then refused).
   - Brokerage sweep cash (`is_cash_equivalent == true`) upserts into `cash_balances` (`Investment Accounts`).

---

## How Tokens Map to Your Accounts (Read Before Phase 2)

A Production **Item** is one institution **login**, not one account. It is spent the moment Link completes, and one `access_token` then covers every account you selected at that login.

- **Select every account at the login** in Link's account-select screen (checking, savings, cards, brokerage, IRA). An account you leave out can be added later through **update mode** with account selection on the same Item. That keeps the same `access_token` and spends **0** Items (Phase 3). Re-linking instead would spend another Item.
- **One login with both bank and brokerage accounts** (for example a Schwab login holding checking and a brokerage account): link it **once**, requesting both products (`["transactions", "investments"]`), and list the same secret twice in `PLAID_TOKEN_REFS`:
  `schwab:transactions:plaid-access-schwab,schwab:investments:plaid-access-schwab`
- **Two different logins at one company** (for example a Fidelity brokerage login and a separate Fidelity NetBenefits 401(k) login) are two Items. Check this before linking: if NetBenefits uses its own username, budget a slot for it.
- **The slug picks the name the app matches on.** `bofa`, `schwab`, `fidelity`, `morgan-stanley` and `synchrony` map to `Bank of America`, `Charles Schwab`, `Fidelity`, `Morgan Stanley` and `Synchrony`, the names your CSV-era accounts already use (for example `Charles Schwab ••••166`).

### How the first sync lands on your existing accounts

The CSVs already created your accounts, cash balances and holdings. On the first Plaid sync each Plaid account is matched to one of them instead of being added twice (`docs/PLAID_SYNC_DESIGN.md` §2.9):

1. An account already linked to that Plaid account is reused.
2. Otherwise, an unlinked account at the same institution whose **last digits agree**: Plaid gives the last 4 (`0166`), CSV labels carry 3–5 (`166`, `85966`). An exact match wins. A shorter match is used only when exactly one account on each side fits (if two of your accounts at that login end in `…166`, neither is reused); otherwise a new account is created rather than merging by guess.
3. Otherwise, a new account is created.

The match is saved, so later syncs reuse it directly. **After each first sync, check `/portfolio` and `/pending` for a duplicate account** (a label ending in Plaid's account name instead of your usual digits). A duplicate means the mask did not match. Tell Claude the two labels so the matching can be fixed; it costs no Item.

---

## Phase 2: Production Token Acquisition (Strict 1-Item-Per-Institution Procedure)

> **Use `scripts/plaid-link.sh <slug> <products>`** (added 2026-12-09). It replaces the Quickstart steps below:
> - It opens Plaid Hosted Link, so Plaid's own page handles each bank's login, OAuth included, and no redirect URI or Quickstart app is needed.
> - It exchanges the token and stores it as `plaid-access-<slug>` with its tags, verified by hash. The token is never shown.
> - It refuses a slug whose secret already holds a token, so you can't spend a second Item by accident. A secret holding exactly `PLACEHOLDER` counts as not linked.
>
> Institutions as Plaid lists them (`/institutions/search`, 2026-12-09):
>
> | Bank | Plaid entry | OAuth |
> |---|---|---|
> | Morgan Stanley | `ins_115699` "Morgan Stanley", not E\*TRADE | no |
> | Bank of America | `ins_127989` "Bank of America" (transactions only) | yes |
> | Amazon store card | `ins_110743` "Amazon.com Store Card", or `ins_116589` "Synchrony Bank" | no |
> | Charles Schwab | `ins_11` "Charles Schwab" | yes; can take up to 5 business days |
> | Fidelity | `ins_12` "Fidelity". There is no separate NetBenefits entry. | yes |

> **STOP & CHECK BEFORE STARTING PHASE 2:**
> - [ ] Phase 1 Sandbox sync passed end-to-end.
> - [ ] Your **Azure Key Vault** is created and `az login` works from your terminal.
> - [ ] Your **password manager** is open to store the secondary offline backup.
> - [ ] You have registered an **`HTTPS` Allowed Redirect URI** in **Developers → API → Allowed redirect URIs** (Plaid Production strictly forbids `http://` for OAuth institutions).

### 2.1 Minimal Product Scoping (Avoid Accidental Future Billing)
Request **only** the product each institution actually needs:
- **Brokerages** (Morgan Stanley, Charles Schwab, Fidelity): `products: ["investments"]`
- **Banks & Credit Cards** (Bank of America, Synchrony): `products: ["transactions"]` *(also includes Balances)*
- **A login that holds both** (bank and brokerage under one username): both products on the one Item (see "How Tokens Map to Your Accounts" above). Never link the same login twice to get the second product.

### 2.2 Linking Order (Test Morgan Stanley First!)
Use Plaid's official Quickstart locally (with `PLAID_ENV=production`) to link **one institution at a time** in this exact order:

| Slot | Institution | Products | Azure Key Vault Secret Name |
| :--- | :--- | :--- | :--- |
| **1 / 10** | **Morgan Stanley** *(test first!)* | `["investments"]` | `plaid-access-morgan-stanley` |
| **2 / 10** | **Charles Schwab** | `["investments"]` | `plaid-access-schwab` |
| **3 / 10** | **Fidelity** | `["investments"]` | `plaid-access-fidelity` |
| **4 / 10** | **Bank of America** | `["transactions"]` | `plaid-access-bofa` |
| **5 / 10** | **Synchrony** | `["transactions"]` | `plaid-access-synchrony` |

*(5 slots remain unused as a safety buffer.)*

### 2.3 Key Vault Hardening (One-Time Setup Before Phase 2)
Before storing any Production token in Azure Key Vault:
1. **Enable Soft-Delete and Purge Protection** on the vault so an accidental deletion is always recoverable:
   ```bash
   az keyvault update \
     --name "<your-key-vault-name>" \
     --enable-soft-delete true \
     --enable-purge-protection true
   ```
2. **Scope Managed Identity to Read-Only (`Key Vault Secrets User`):**
   - `budget-tracker`'s Managed Identity should only have `get` / `list` on secrets — never `set` or `delete`.
3. **Separate `PLAID_SECRET` from Access Tokens:**
   - Store `PLAID_CLIENT_ID` and `PLAID_SECRET` in a separate vault/app-config scope (and a separate password manager entry) from the `plaid-access-*` tokens so a single leak cannot access any bank account.

### 2.4 Immediate Dual-Backup Checklist (Repeat After EACH Single Link)
Immediately after Plaid Quickstart returns `{ "access_token": "access-production-...", "item_id": "..." }`:

1. **Save to Azure Key Vault WITH Metadata Tags** (so sandbox vs. production and `item_id` are unambiguous 6 months later):
   ```bash
   az keyvault secret set \
     --vault-name "<your-key-vault-name>" \
     --name "plaid-access-<institution-slug>" \
     --value "<access-production-...>" \
     --tags institution="<Institution Name>" \
            item_id="<plaid-item-id>" \
            environment="production" \
            products="<investments|transactions>" \
            linked_date="$(date -u +%Y-%m-%d)"
   ```
2. **Save to Password Manager (Offline Backup):**
   - Store `institution`, `item_id`, `access_token`, `products`, and `linked_date` in a secure note (kept in a separate entry from `PLAID_SECRET`).
3. **Verify the Morgan Stanley token BEFORE linking slots 2–5:**
   - Call `/investments/holdings/get` once against `plaid-access-morgan-stanley` to confirm Trial OAuth returned real ticker-level holdings.
   - Only proceed to Schwab, Fidelity, Bank of America, and Synchrony once Morgan Stanley is confirmed working.
4. **Clear terminal history / quickstart logs** so no plaintext `access_token` lingers on disk.
5. **Webhooks (Optional):**
   - You can skip webhooks initially and poll on a schedule. If you add webhooks later, Plaid's `/item/webhook/update` updates the webhook URL on the existing Item with **0** re-links and **0** Trial slots consumed.

---

## Phase 3: Re-Authentication Procedure (`ITEM_LOGIN_REQUIRED` — 0 Extra Items)

Eventually an institution will expire consent, require a new MFA prompt, or need a password update. When that happens:
- **`budget-tracker`'s only job is to detect `ITEM_LOGIN_REQUIRED` and alert you** (it never runs Link itself).
- **NEVER create a new Link Item** (that would burn another of your 10 Trial slots).

### Step-by-Step Update Mode Procedure
1. Retrieve the existing `access_token` for that institution from Azure Key Vault (never pass a new/blank token).
2. Create an **Update Mode** `link_token` by passing `access_token` (and your registered `https://` `redirect_uri`, **omitting `products`**) to `/link/token/create`:
   ```bash
   curl -s -X POST https://production.plaid.com/link/token/create \
     -H 'Content-Type: application/json' \
     -d "{
       \"client_id\": \"$PLAID_CLIENT_ID\",
       \"secret\": \"$PLAID_SECRET\",
       \"user\": { \"client_user_id\": \"owner\" },
       \"client_name\": \"Budget Tracker\",
       \"country_codes\": [\"US\"],
       \"language\": \"en\",
       \"redirect_uri\": \"https://<your-registered-redirect-uri>\",
       \"access_token\": \"<EXISTING_ACCESS_TOKEN>\"
     }"
   ```
3. Launch Plaid Link (via Quickstart) with that `link_token` and complete the bank's 2FA / login prompt.
4. **Do NOT call `/item/public_token/exchange`** — Update Mode repairs the **exact same `item_id` and `access_token`** in place and consumes **0** Trial slots.
5. Re-run sync in `budget-tracker` to confirm `ITEM_LOGIN_REQUIRED` has cleared.

---

## Phase 4: Upgrade / Billing Guardrails

- **Upgrading off Trial is permanent** (you cannot revert to the Trial plan once you submit a Production application).
- Review the exact Pay-as-you-go rate sheet shown in the Plaid Dashboard before clicking submit (`Investments Holdings` and `Investments Transactions` are billed separately; you only need `Holdings`).
- Note that **Fidelity** may require an additional OAuth access request on the Plaid Dashboard's OAuth Institutions page after upgrading.
