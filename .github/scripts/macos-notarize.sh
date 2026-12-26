#!/bin/bash
# Developer ID signing and notarization of a macOS app on a GitHub runner.
# Copied unchanged from the project template. macOS runners have Bash 3.2 only.
#
# Usage:
#   macos-notarize.sh check        fail unless this run can sign and notarize: the secrets are
#                                  set (any OS) and, on macOS, the certificate and the Apple ID
#                                  work. Run it before anything is built.
#   macos-notarize.sh import       check, then keep the certificate in a throwaway keychain and
#                                  export SIGN_KEYCHAIN for the later steps
#   macos-notarize.sh submit ZIP   notarize ZIP; without "Accepted", print Apple's log and exit 1
#   macos-notarize.sh verify ZIP   the app inside the zip that ships is signed, notarized and
#                                  stapled. Run it last, before the upload.
# Env (the secrets of the same names):
#   check, import: APPLE_CERTIFICATE, APPLE_CERTIFICATE_PASSWORD, APPLE_SIGNING_IDENTITY,
#                  APPLE_ID, APPLE_PASSWORD, APPLE_TEAM_ID
#   submit:        APPLE_ID, APPLE_PASSWORD, APPLE_TEAM_ID
set -euo pipefail

fail() { echo "::error::$*"; exit 1; }

need() {
  local n missing=
  for n in "$@"; do [ -n "${!n:-}" ] || missing="$missing $n"; done
  [ -z "$missing" ] || fail "secrets not set for this repository:$missing"
}

import_certificate() {
  local keychain="$RUNNER_TEMP/signing.keychain-db" p12="$RUNNER_TEMP/cert.p12" password
  password=$(uuidgen)
  printf '%s' "$APPLE_CERTIFICATE" | base64 --decode >"$p12"
  security create-keychain -p "$password" "$keychain"
  security set-keychain-settings -lut 21600 "$keychain"
  security unlock-keychain -p "$password" "$keychain"
  security import "$p12" -k "$keychain" -P "$APPLE_CERTIFICATE_PASSWORD" -T /usr/bin/codesign
  rm "$p12"
  security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$password" "$keychain" >/dev/null
  case "$(security find-identity -p codesigning "$keychain")" in
  *"\"$APPLE_SIGNING_IDENTITY\""*) ;;
  *) fail "APPLE_CERTIFICATE does not hold APPLE_SIGNING_IDENTITY" ;;
  esac
}

case "${1:-}" in
check | import)
  need APPLE_CERTIFICATE APPLE_CERTIFICATE_PASSWORD APPLE_SIGNING_IDENTITY APPLE_ID APPLE_PASSWORD APPLE_TEAM_ID
  if [ "$(uname)" = Darwin ]; then
    xcrun notarytool history --apple-id "$APPLE_ID" --password "$APPLE_PASSWORD" \
      --team-id "$APPLE_TEAM_ID" >/dev/null || fail "Apple refused APPLE_ID, APPLE_PASSWORD and APPLE_TEAM_ID"
    import_certificate
    if [ "$1" = check ]; then
      security delete-keychain "$RUNNER_TEMP/signing.keychain-db"
    else
      # shellcheck disable=SC2046
      security list-keychains -d user -s "$RUNNER_TEMP/signing.keychain-db" \
        $(security list-keychains -d user | tr -d '"')
      echo "SIGN_KEYCHAIN=$RUNNER_TEMP/signing.keychain-db" >>"$GITHUB_ENV"
    fi
  elif [ "$1" = import ]; then
    fail "import needs a macOS runner"
  fi
  echo "ready to sign and notarize"
  ;;
submit)
  zip=${2:?usage: macos-notarize.sh submit ZIP}
  need APPLE_ID APPLE_PASSWORD APPLE_TEAM_ID
  auth=(--apple-id "$APPLE_ID" --password "$APPLE_PASSWORD" --team-id "$APPLE_TEAM_ID")
  result="$RUNNER_TEMP/notary.json"
  xcrun notarytool submit "$zip" "${auth[@]}" --wait --timeout 30m --output-format json >"$result" || true
  cat "$result"
  id=$(plutil -extract id raw -o - "$result" 2>/dev/null || true)
  status=$(plutil -extract status raw -o - "$result" 2>/dev/null || true)
  if [ "$status" != Accepted ]; then
    [ -z "$id" ] || xcrun notarytool log "$id" "${auth[@]}"
    fail "notarization of $(basename "$zip") ended as ${status:-no answer}"
  fi
  ;;
verify)
  zip=${2:?usage: macos-notarize.sh verify ZIP}
  dir=$(mktemp -d "${RUNNER_TEMP:-/tmp}/verify.XXXXXX")
  ditto -x -k "$zip" "$dir"
  found=
  for app in "$dir"/*.app "$dir"/*/*.app; do
    [ -d "$app" ] || continue
    found=1
    name="$(basename "$app") in $(basename "$zip")"
    codesign --verify --deep --strict "$app" || fail "$name: the signature is broken"
    xcrun stapler validate "$app" || fail "$name: no notarization ticket is stapled to it"
    answer=$(spctl --assess --type execute --verbose=2 "$app" 2>&1) || true
    case "$answer" in
    *"source=Notarized Developer ID"*) echo "$name: signed, notarized and stapled" ;;
    *) fail "$name: Gatekeeper refuses it: $answer" ;;
    esac
  done
  rm -rf "$dir"
  [ -n "$found" ] || fail "no app in $(basename "$zip")"
  ;;
*)
  sed -n '2,18p' "$0"
  exit 2
  ;;
esac
