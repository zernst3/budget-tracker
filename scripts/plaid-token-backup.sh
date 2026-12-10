#!/usr/bin/env bash
# Encrypted copy of the Plaid access tokens, kept OUTSIDE Azure.
#
# Why: a lost Plaid access token cannot be fetched again from Plaid; the bank
# has to be re-linked, which creates new account ids and a round of triage.
# Key Vault already covers deletion (soft delete + purge protection), mistakes
# (secret versions) and an East US outage (replication to West US). What it
# cannot cover is losing the Azure subscription or account itself: Key Vault's
# own backup blobs only restore inside the same subscription. This file is the
# copy for that case (SPIRIT-ROBUSTNESS-1; ARCH-IAC-1: secrets never in the repo).
#
# Usage:
#   scripts/plaid-token-backup.sh export  [--vault NAME] [--out FILE]
#   scripts/plaid-token-backup.sh verify  FILE [--vault NAME]
#   scripts/plaid-token-backup.sh restore FILE --vault NAME [--force] [--dry-run]
#
#   export   reads every `plaid-access-*` secret, encrypts them into FILE and then
#            runs verify (you type the passphrase a second time, which also
#            proves you remember it).
#   verify   decrypts FILE in memory and compares each token with the vault by
#            SHA-256 only. Prints OK / MISMATCH / MISSING, never a value.
#   restore  writes the tokens into a vault. Skips secrets that already exist
#            unless --force; --dry-run only lists what it would do.
#
# Encryption: OpenSSL AES-256-CBC, key from PBKDF2-SHA256 with 600,000
# iterations and a random salt. The passphrase is typed at the terminal prompt;
# it never appears on a command line, in the environment or in a log. Token
# values only ever exist in this process's memory and in pipes, never in a
# plaintext file, and are never printed.
#
# Keep FILE and the passphrase somewhere outside Azure and apart from each other
# (e.g. the file on an external drive or in a password manager attachment, the
# passphrase in the password manager). Re-run export after linking or
# re-linking a bank.
#
# Plaid's client id and secret are not included: they can be re-issued from the
# Plaid dashboard at any time, the access tokens cannot.
#
# Testing hooks (not for normal use): AZ overrides the az binary;
# TOKEN_BACKUP_PASS_ENV names an environment variable holding the passphrase,
# for non-interactive tests with throwaway data.
#
# Compatible with macOS default Bash 3.2.
set -euo pipefail
set +x # never trace: values pass through variables

DEFAULT_VAULT="budgettrackerprodkv"
SECRET_PREFIX="plaid-access-"
FORMAT_HEADER="# plaid-token-backup v1"
PBKDF2_ITER=600000
AZ="${AZ:-az}"

die() {
  echo "error: $*" >&2
  exit 1
}

usage() {
  sed -n '13,15p' "$0" | sed 's/^# \{0,1\}//' >&2
  exit 2
}

# Passphrase source for openssl: the terminal prompt, unless a test names an
# environment variable (openssl reads `env:NAME` itself, so the value is never
# on a command line).
pass_args() {
  if [[ -n "${TOKEN_BACKUP_PASS_ENV:-}" ]]; then
    printf '%s\n' "-pass" "env:${TOKEN_BACKUP_PASS_ENV}"
  fi
}

encrypt_to() {
  local out="$1"
  local args=()
  local a
  while IFS= read -r a; do [[ -n "$a" ]] && args+=("$a"); done < <(pass_args)
  openssl enc -aes-256-cbc -salt -pbkdf2 -iter "$PBKDF2_ITER" -md sha256 \
    ${args[@]+"${args[@]}"} -out "$out"
}

decrypt_from() {
  local in="$1"
  local args=()
  local a
  while IFS= read -r a; do [[ -n "$a" ]] && args+=("$a"); done < <(pass_args)
  openssl enc -d -aes-256-cbc -pbkdf2 -iter "$PBKDF2_ITER" -md sha256 \
    ${args[@]+"${args[@]}"} -in "$in"
}

b64() { openssl base64 -A; }
unb64() { openssl base64 -d -A; }
sha() { shasum -a 256 | cut -d' ' -f1; }

list_token_names() {
  local vault="$1"
  "$AZ" keyvault secret list --vault-name "$vault" \
    --query "[?starts_with(name, '${SECRET_PREFIX}')].name" -o tsv | sort
}

# Prints the value to stdout for a pipe; callers never echo it.
get_value() {
  "$AZ" keyvault secret show --vault-name "$1" --name "$2" --query value -o tsv
}

# Writes the plaintext backup to stdout: a header, then one
# `name<TAB>base64(value)` line per token.
emit_plaintext() {
  local vault="$1"
  shift
  local name value
  printf '%s vault=%s exported=%s\n' "$FORMAT_HEADER" "$vault" \
    "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  for name in "$@"; do
    value="$(get_value "$vault" "$name")"
    [[ -n "$value" ]] || die "secret ${name} is empty"
    printf '%s\t%s\n' "$name" "$(printf '%s' "$value" | b64)"
    value=""
  done
}

cmd_export() {
  local vault="$DEFAULT_VAULT"
  local out="plaid-tokens-$(date +%Y-%m-%d).enc"
  while [[ $# -gt 0 ]]; do
    case "$1" in
      --vault) vault="${2:?--vault needs a name}"; shift 2 ;;
      --out) out="${2:?--out needs a file}"; shift 2 ;;
      *) usage ;;
    esac
  done
  [[ -e "$out" ]] && die "${out} already exists; choose another --out"

  local names=()
  local n
  while IFS= read -r n; do [[ -n "$n" ]] && names+=("$n"); done \
    < <(list_token_names "$vault")
  [[ ${#names[@]} -gt 0 ]] || die "no ${SECRET_PREFIX}* secrets in ${vault}"

  echo "Exporting ${#names[@]} token(s) from ${vault}: ${names[*]}"
  echo "Choose a passphrase (you will type it twice, then once more to verify)."
  umask 077
  # Plaintext goes straight from memory into openssl through a pipe; if
  # anything fails, remove the partial file.
  if ! emit_plaintext "$vault" "${names[@]}" | encrypt_to "$out"; then
    rm -f "$out"
    die "export failed; no file written"
  fi
  chmod 600 "$out"
  echo "Wrote ${out}. Verifying it against the vault..."
  cmd_verify "$out" --vault "$vault"
}

cmd_verify() {
  local file="${1:-}"
  [[ -n "$file" && -f "$file" ]] || usage
  shift
  local vault="$DEFAULT_VAULT"
  while [[ $# -gt 0 ]]; do
    case "$1" in
      --vault) vault="${2:?--vault needs a name}"; shift 2 ;;
      *) usage ;;
    esac
  done

  local plain
  plain="$(decrypt_from "$file")" || die "could not decrypt ${file} (wrong passphrase?)"
  local header="${plain%%$'\n'*}"
  [[ "$header" == "$FORMAT_HEADER"* ]] || die "${file} is not a plaid-token-backup v1 file"
  echo "Backup: ${header#\# }"

  local failures=0 seen=" " name enc want have current
  while IFS=$'\t' read -r name enc; do
    [[ -z "$name" || "$name" == \#* ]] && continue
    seen="${seen}${name} "
    want="$(printf '%s' "$enc" | unb64 | sha)"
    if current="$(get_value "$vault" "$name" 2>/dev/null)" && [[ -n "$current" ]]; then
      have="$(printf '%s' "$current" | sha)"
      current=""
      if [[ "$want" == "$have" ]]; then
        echo "  OK        ${name}"
      else
        echo "  MISMATCH  ${name} (the vault holds a newer or different token)"
        failures=$((failures + 1))
      fi
    else
      echo "  MISSING   ${name} (in the backup, not in ${vault})"
      failures=$((failures + 1))
    fi
  done <<< "$plain"
  plain=""

  local n
  while IFS= read -r n; do
    [[ -z "$n" ]] && continue
    case "$seen" in
      *" ${n} "*) ;;
      *)
        echo "  NOT BACKED UP  ${n} (in ${vault}, not in the backup: re-run export)"
        failures=$((failures + 1))
        ;;
    esac
  done < <(list_token_names "$vault")

  if [[ $failures -eq 0 ]]; then
    echo "Verified: the backup matches ${vault}."
  else
    echo "${failures} problem(s) found." >&2
    return 1
  fi
}

cmd_restore() {
  local file="${1:-}"
  [[ -n "$file" && -f "$file" ]] || usage
  shift
  local vault="" force=0 dry=0
  while [[ $# -gt 0 ]]; do
    case "$1" in
      --vault) vault="${2:?--vault needs a name}"; shift 2 ;;
      --force) force=1; shift ;;
      --dry-run) dry=1; shift ;;
      *) usage ;;
    esac
  done
  [[ -n "$vault" ]] || die "restore needs --vault NAME (no default, on purpose)"

  local plain
  plain="$(decrypt_from "$file")" || die "could not decrypt ${file} (wrong passphrase?)"
  [[ "${plain%%$'\n'*}" == "$FORMAT_HEADER"* ]] || die "${file} is not a plaid-token-backup v1 file"

  local existing=" " n
  while IFS= read -r n; do [[ -n "$n" ]] && existing="${existing}${n} "; done \
    < <(list_token_names "$vault")

  local name enc
  while IFS=$'\t' read -r name enc; do
    [[ -z "$name" || "$name" == \#* ]] && continue
    case "$existing" in
      *" ${name} "*)
        if [[ $force -eq 0 ]]; then
          echo "  SKIP      ${name} (exists in ${vault}; --force to overwrite)"
          continue
        fi
        ;;
    esac
    if [[ $dry -eq 1 ]]; then
      echo "  WOULD SET ${name}"
      continue
    fi
    # --file reads the value from a pipe, so it never appears on a command line.
    "$AZ" keyvault secret set --vault-name "$vault" --name "$name" \
      --encoding utf-8 --file <(printf '%s' "$enc" | unb64) -o none
    echo "  SET       ${name}"
  done <<< "$plain"
  plain=""
}

main() {
  [[ $# -ge 1 ]] || usage
  local cmd="$1"
  shift
  case "$cmd" in
    export) cmd_export "$@" ;;
    verify) cmd_verify "$@" ;;
    restore) cmd_restore "$@" ;;
    *) usage ;;
  esac
}

main "$@"
