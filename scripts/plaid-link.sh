#!/usr/bin/env bash
# Link one bank login to Plaid Production and store its access token in Key
# Vault, without the token ever appearing on screen or on disk outside a
# private temp dir that is deleted on exit.
#
#   ./scripts/plaid-link.sh <slug> <products>
#
#   <slug>      bofa | synchrony | schwab | morgan-stanley | fidelity
#               (the token is stored as the vault secret plaid-access-<slug>)
#   <products>  transactions | investments | transactions,investments
#
# Example: ./scripts/plaid-link.sh morgan-stanley investments
#
# Each completed link spends 1 of the Trial plan's 10 Production Items, for
# good: removing an Item does not give the slot back. See
# docs/PLAID_TOKEN_RUNBOOK.md.
#
# How it works (Plaid Hosted Link, https://plaid.com/docs/link/hosted-link/):
#   1. Reads plaid-client-id and plaid-secret from the vault.
#   2. /link/token/create with a `hosted_link` object; Plaid returns a
#      hosted_link_url, opened in your browser. You log in to the bank there,
#      on Plaid's own page (OAuth banks redirect through Plaid by themselves).
#   3. Polls /link/token/get until the session finishes, then takes
#      link_sessions[].results.item_add_results[].public_token (valid 30 min).
#   4. /item/public_token/exchange -> access_token + item_id.
#   5. Stores the access token as plaid-access-<slug>, tagged with institution,
#      item_id, products and date, and prints the accounts it covers (names
#      and last 4 digits only).
#
# Settings (optional):
#   VAULT=budgettrackerprodkv         vault holding the credentials and tokens
#   A token secret may exist beforehand holding exactly PLACEHOLDER: it is
#   treated as not linked and replaced. Any other existing value is refused.
#
#   PLAID_LINK_SANDBOX=1              test against sandbox.plaid.com: uses the
#                                     PLAID_CLIENT_ID / PLAID_SECRET environment
#                                     variables, makes a test Item through
#                                     /sandbox/public_token/create instead of
#                                     opening a browser, and stores nothing.
set -euo pipefail

VAULT="${VAULT:-budgettrackerprodkv}"
SANDBOX="${PLAID_LINK_SANDBOX:-0}"
POLL_SECONDS=5
# Value of a vault secret created ahead of time but not linked yet.
PLACEHOLDER="PLACEHOLDER"
POLL_LIMIT_SECONDS=1800

die() { echo "Error: $*" >&2; exit 1; }

[[ $# -eq 2 ]] || die "usage: $0 <slug> <transactions|investments|transactions,investments>"
SLUG="$1"
PRODUCTS="$2"
[[ "$SLUG" =~ ^[a-z0-9]+(-[a-z0-9]+)*$ ]] || die "slug must be lowercase letters, digits and dashes (e.g. morgan-stanley)"
case "$PRODUCTS" in
  transactions | investments | transactions,investments | investments,transactions) ;;
  *) die "products must be transactions, investments, or transactions,investments" ;;
esac
SECRET_NAME="plaid-access-${SLUG}"

command -v python3 >/dev/null || die "python3 is required"
command -v curl >/dev/null || die "curl is required"

umask 077
WORK="$(mktemp -d "${TMPDIR:-/tmp}/plaid-link.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

# --- credentials, kept in files so they never appear in a process list -------
if [[ "$SANDBOX" == "1" ]]; then
  BASE="https://sandbox.plaid.com"
  [[ -n "${PLAID_CLIENT_ID:-}" && -n "${PLAID_SECRET:-}" ]] || die "sandbox mode needs PLAID_CLIENT_ID and PLAID_SECRET in the environment"
  printf '%s' "$PLAID_CLIENT_ID" > "$WORK/client_id"
  printf '%s' "$PLAID_SECRET" > "$WORK/secret"
  echo "==> Sandbox mode: nothing will be stored."
else
  BASE="https://production.plaid.com"
  command -v az >/dev/null || die "the Azure CLI (az) is required"
  az account show -o none 2>/dev/null || die "run 'az login' first"
  az keyvault secret show --vault-name "$VAULT" --name plaid-client-id --query value -o tsv | tr -d '\r\n' > "$WORK/client_id" \
    || die "could not read plaid-client-id from $VAULT"
  az keyvault secret show --vault-name "$VAULT" --name plaid-secret --query value -o tsv | tr -d '\r\n' > "$WORK/secret" \
    || die "could not read plaid-secret from $VAULT"
  [[ -s "$WORK/client_id" && -s "$WORK/secret" ]] || die "plaid-client-id or plaid-secret is empty in $VAULT"
  for f in client_id secret; do
    [[ "$(cat "$WORK/$f")" != "$PLACEHOLDER" ]] || die "plaid-${f/_/-} in $VAULT is still the placeholder; put the real value in first"
  done
  # An existing token is refused (linking again would spend another Item),
  # unless it still holds the placeholder value, which counts as not linked.
  if az keyvault secret show --vault-name "$VAULT" --name "$SECRET_NAME" --query value -o tsv > "$WORK/existing" 2>/dev/null; then
    if [[ "$(tr -d '\r\n' < "$WORK/existing")" != "$PLACEHOLDER" ]]; then
      die "$SECRET_NAME already holds a token in $VAULT. Linking again would spend another Item. To add accounts or fix a login, use update mode (docs/PLAID_TOKEN_RUNBOOK.md, Phase 3)."
    fi
    echo "==> $SECRET_NAME holds the placeholder; it will be replaced by the real token."
  fi
  rm -f "$WORK/existing"
  echo
  echo "This links ONE login and spends 1 of your 10 Plaid Trial Items, permanently."
  echo "  login:    $SLUG"
  echo "  products: $PRODUCTS"
  echo "  stored as: $SECRET_NAME in $VAULT"
  printf 'Type the slug (%s) to continue: ' "$SLUG"
  read -r answer
  [[ "$answer" == "$SLUG" ]] || die "not confirmed; nothing was done"
fi

# py <script> [args...]: run isolated Python with the work dir as argv[1].
py() { local code="$1"; shift; python3 -I -c "$code" "$WORK" "$@"; }

# plaid <endpoint> <body-file> <out-file>: POST, fail on an HTTP error with
# Plaid's error code and message (never the request body).
plaid() {
  local endpoint="$1" body="$2" out="$3" status
  status="$(curl -sS -o "$out" -w '%{http_code}' -X POST "${BASE}${endpoint}" \
    -H 'Content-Type: application/json' --data-binary @"$body")"
  if [[ "$status" != "200" ]]; then
    py 'import json,sys
try:
    e=json.load(open(sys.argv[2]))
    print("Plaid error:", e.get("error_code"), "-", e.get("error_message"), file=sys.stderr)
except Exception:
    print("Plaid error: unreadable response", file=sys.stderr)' "$out"
    die "${endpoint} returned HTTP ${status}"
  fi
}

# --- 1. link token with Hosted Link -----------------------------------------
py 'import json,sys,os
w=sys.argv[1]; products=sys.argv[2].split(",")
body={
  "client_id": open(os.path.join(w,"client_id")).read(),
  "secret": open(os.path.join(w,"secret")).read(),
  "client_name": "Budget Tracker",
  "language": "en",
  "country_codes": ["US"],
  "user": {"client_user_id": "budget-owner"},
  "products": products,
  "hosted_link": {"url_lifetime_seconds": 1800},
}
json.dump(body, open(os.path.join(w,"link_req.json"),"w"))' "$PRODUCTS"
plaid /link/token/create "$WORK/link_req.json" "$WORK/link_resp.json"
py 'import json,sys,os
r=json.load(open(os.path.join(sys.argv[1],"link_resp.json")))
open(os.path.join(sys.argv[1],"link_token"),"w").write(r["link_token"])
open(os.path.join(sys.argv[1],"hosted_url"),"w").write(r.get("hosted_link_url",""))'
[[ -s "$WORK/hosted_url" ]] || die "Plaid returned no hosted_link_url"
echo "==> Link token created."

# --- 2. the user links the bank (or a sandbox test Item is made) -----------
if [[ "$SANDBOX" == "1" ]]; then
  py 'import json,sys,os
w=sys.argv[1]; products=sys.argv[2].split(",")
json.dump({"client_id": open(os.path.join(w,"client_id")).read(),
           "secret": open(os.path.join(w,"secret")).read(),
           "institution_id": "ins_109508",
           "initial_products": products},
          open(os.path.join(w,"sbx_req.json"),"w"))' "$PRODUCTS"
  plaid /sandbox/public_token/create "$WORK/sbx_req.json" "$WORK/sbx_resp.json"
  py 'import json,sys,os
r=json.load(open(os.path.join(sys.argv[1],"sbx_resp.json")))
open(os.path.join(sys.argv[1],"public_token"),"w").write(r["public_token"])'
  # Exercise the polling request shape too: the session list is empty here.
  py 'import json,sys,os
w=sys.argv[1]
json.dump({"client_id": open(os.path.join(w,"client_id")).read(),
           "secret": open(os.path.join(w,"secret")).read(),
           "link_token": open(os.path.join(w,"link_token")).read()},
          open(os.path.join(w,"get_req.json"),"w"))'
  plaid /link/token/get "$WORK/get_req.json" "$WORK/get_resp.json"
  echo "==> Sandbox: /link/token/get answered; test Item created without a browser."
else
  echo
  echo "==> Opening Plaid in your browser. Log in to the bank there and select EVERY account"
  echo "    at this login. The page is valid for 30 minutes. If it does not open, use:"
  echo "    $(cat "$WORK/hosted_url")"
  open "$(cat "$WORK/hosted_url")" 2>/dev/null || true
  echo
  echo "==> Waiting for you to finish in the browser..."
  py 'import json,sys,os
w=sys.argv[1]
json.dump({"client_id": open(os.path.join(w,"client_id")).read(),
           "secret": open(os.path.join(w,"secret")).read(),
           "link_token": open(os.path.join(w,"link_token")).read()},
          open(os.path.join(w,"get_req.json"),"w"))'
  waited=0
  while :; do
    plaid /link/token/get "$WORK/get_req.json" "$WORK/get_resp.json"
    # Prints "token" once a public token exists, "exited" when a session
    # finished without one, otherwise "waiting".
    state="$(py 'import json,sys,os
w=sys.argv[1]
r=json.load(open(os.path.join(w,"get_resp.json")))
token=None; finished=False
for s in r.get("link_sessions") or []:
    if s.get("finished_at"):
        finished=True
    for res in ((s.get("results") or {}).get("item_add_results") or []):
        if res.get("public_token"):
            token=res["public_token"]
    if not token and (s.get("on_success") or {}).get("public_token"):
        token=s["on_success"]["public_token"]
if token:
    open(os.path.join(w,"public_token"),"w").write(token); print("token")
elif finished:
    print("exited")
else:
    print("waiting")')"
    case "$state" in
      token) break ;;
      exited) die "the Plaid session ended without connecting a bank. If no account was linked, no Item was spent; run the script again." ;;
    esac
    waited=$((waited + POLL_SECONDS))
    [[ $waited -lt $POLL_LIMIT_SECONDS ]] || die "gave up after 30 minutes without a finished link"
    sleep "$POLL_SECONDS"
  done
  echo "==> Bank linked."
fi

# --- 3. exchange the public token -------------------------------------------
py 'import json,sys,os
w=sys.argv[1]
json.dump({"client_id": open(os.path.join(w,"client_id")).read(),
           "secret": open(os.path.join(w,"secret")).read(),
           "public_token": open(os.path.join(w,"public_token")).read()},
          open(os.path.join(w,"xchg_req.json"),"w"))'
plaid /item/public_token/exchange "$WORK/xchg_req.json" "$WORK/xchg_resp.json"
py 'import json,sys,os
w=sys.argv[1]
r=json.load(open(os.path.join(w,"xchg_resp.json")))
open(os.path.join(w,"access_token"),"w").write(r["access_token"])
open(os.path.join(w,"item_id"),"w").write(r["item_id"])'
rm -f "$WORK/public_token" "$WORK/xchg_resp.json"

# --- 4. what the Item covers (names and last 4 digits only) -----------------
py 'import json,sys,os
w=sys.argv[1]
json.dump({"client_id": open(os.path.join(w,"client_id")).read(),
           "secret": open(os.path.join(w,"secret")).read(),
           "access_token": open(os.path.join(w,"access_token")).read()},
          open(os.path.join(w,"tok_req.json"),"w"))'
plaid /item/get "$WORK/tok_req.json" "$WORK/item_resp.json"
plaid /accounts/get "$WORK/tok_req.json" "$WORK/accounts_resp.json"
INSTITUTION="$(py 'import json,sys,os
r=json.load(open(os.path.join(sys.argv[1],"item_resp.json")))
print(r["item"].get("institution_name") or r["item"].get("institution_id") or "unknown")')"
echo
echo "==> ${INSTITUTION}: accounts on this login"
py 'import json,sys,os
r=json.load(open(os.path.join(sys.argv[1],"accounts_resp.json")))
for a in r.get("accounts", []):
    print("    - {} ({}/{}) ending {}".format(a.get("name"), a.get("type"), a.get("subtype"), a.get("mask") or "?"))'
if [[ "$PRODUCTS" == *investments* ]]; then
  plaid /investments/holdings/get "$WORK/tok_req.json" "$WORK/holdings_resp.json"
  py 'import json,sys,os
r=json.load(open(os.path.join(sys.argv[1],"holdings_resp.json")))
print("    holdings returned: {}".format(len(r.get("holdings", []))))'
fi

# --- 5. store the token -------------------------------------------------------
if [[ "$SANDBOX" == "1" ]]; then
  echo
  echo "==> Sandbox: not stored. The Production run stores it as $SECRET_NAME."
  exit 0
fi
TAG_PRODUCTS="${PRODUCTS//,/+}"
az keyvault secret set --vault-name "$VAULT" --name "$SECRET_NAME" \
  --file "$WORK/access_token" --encoding utf-8 \
  --tags institution="$INSTITUTION" item_id="$(cat "$WORK/item_id")" environment=production \
         products="$TAG_PRODUCTS" linked_date="$(date -u +%Y-%m-%d)" \
  -o none || die "storing the token failed. Do NOT link again: ask for help to recover it from this run's Plaid Item before it is lost."
stored_hash="$(az keyvault secret show --vault-name "$VAULT" --name "$SECRET_NAME" --query value -o tsv | tr -d '\r\n' | shasum -a 256 | cut -c1-16)"
local_hash="$(shasum -a 256 < "$WORK/access_token" | cut -c1-16)"
[[ "$stored_hash" == "$local_hash" ]] || die "the stored token does not match what Plaid returned"
echo
echo "==> Stored as $SECRET_NAME in $VAULT (verified)."
echo "    PLAID_TOKEN_REFS entries for this login:"
IFS=',' read -r -a prods <<< "$PRODUCTS"
for p in "${prods[@]}"; do echo "      ${SLUG}:${p}:${SECRET_NAME}"; done
echo
echo "    Password-manager backup (copies the token to your clipboard, never shown;"
echo "    paste it into a secure note, then clear the clipboard with: pbcopy < /dev/null):"
echo "      az keyvault secret show --vault-name $VAULT --name $SECRET_NAME --query value -o tsv | tr -d '\\n' | pbcopy"
