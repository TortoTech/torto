#!/usr/bin/env bash
# Optional Developer ID signing for GitHub Actions; no credentials are bundled.
set -euo pipefail
umask 077

mode="${1:-}"
identity="${MACOS_SIGNING_IDENTITY:-}"
keychain="${RUNNER_TEMP:?RUNNER_TEMP is required}/torto-signing.keychain-db"
marker="$RUNNER_TEMP/torto-signing-created"

case "$mode" in
  import)
    if [[ -z "$identity" ]]; then
      if [[ -n "${MACOS_CERTIFICATE_P12_BASE64:-}" || -n "${MACOS_CERTIFICATE_PASSWORD:-}" ]]; then
        echo "Set MACOS_SIGNING_IDENTITY together with both certificate secrets." >&2
        exit 1
      fi
      if [[ "${MACOS_REQUIRE_SIGNED_RELEASE:-0}" == "1" ]]; then
        echo "Release builds require MACOS_SIGNING_IDENTITY, MACOS_CERTIFICATE_P12_BASE64, and MACOS_CERTIFICATE_PASSWORD." >&2
        exit 1
      fi
      echo "Developer ID is not configured; this build will use ad-hoc signing."
      exit 0
    fi
    [[ "$identity" == "Developer ID Application: "* ]] || {
      echo "MACOS_SIGNING_IDENTITY must name a Developer ID Application certificate." >&2
      exit 1
    }
    : "${MACOS_CERTIFICATE_P12_BASE64:?Set the base64-encoded signing certificate secret}"
    : "${MACOS_CERTIFICATE_PASSWORD:?Set the signing certificate password secret}"
    [[ ! -e "$keychain" && ! -e "$marker" ]] || {
      echo "Refusing to replace an existing signing keychain." >&2
      exit 1
    }
    certificate_path="$RUNNER_TEMP/torto-signing.p12"
    trap 'rm -f "$certificate_path"' EXIT
    printf '%s' "$MACOS_CERTIFICATE_P12_BASE64" | base64 --decode > "$certificate_path"
    keychain_password="$(openssl rand -hex 32)"
    security create-keychain -p "$keychain_password" "$keychain"
    touch "$marker"
    security set-keychain-settings -lut 21600 "$keychain"
    security unlock-keychain -p "$keychain_password" "$keychain"
    existing_keychains=()
    while IFS= read -r line; do
      trimmed="$(printf '%s' "$line" | sed -e 's/^[[:space:]]*//' -e 's/^"//' -e 's/"$//')"
      [[ -n "$trimmed" ]] && existing_keychains+=("$trimmed")
    done < <(security list-keychains -d user)
    security list-keychains -d user -s "$keychain" "${existing_keychains[@]}"
    security import "$certificate_path" -k "$keychain" -P "$MACOS_CERTIFICATE_PASSWORD" \
      -T /usr/bin/codesign -T /usr/bin/security
    security set-key-partition-list -S apple-tool:,apple:,codesign: -s \
      -k "$keychain_password" "$keychain" > /dev/null
    if ! security find-identity -v -p codesigning "$keychain" | grep -Fq "$identity"; then
      echo "Imported keychain does not contain a valid codesigning identity matching MACOS_SIGNING_IDENTITY." >&2
      security find-identity -v -p codesigning "$keychain" >&2
      exit 1
    fi
    ;;
  sign)
    app="${2:?Pass the application bundle path}"
    helper="$app/Contents/MacOS/TortoUpdater"
    helper_id="org.tortotech.torto.updater"
    bundle_id="$(plutil -extract CFBundleIdentifier raw -o - "$app/Contents/Info.plist")"
    [[ "$bundle_id" == "org.tortotech.torto" ]] || {
      echo "Unexpected application bundle identifier: $bundle_id" >&2
      exit 1
    }
    if [[ -n "$identity" ]]; then
      [[ "$identity" == "Developer ID Application: "* && -f "$marker" && -f "$keychain" ]] || {
        echo "Import the configured Developer ID certificate before signing." >&2
        exit 1
      }
      signing=(--options runtime --timestamp --keychain "$keychain" --sign "$identity")
    else
      echo "Ad-hoc signing: rebuilt apps may require Keychain authorization again."
      signing=(--sign -)
    fi
    # The shipped helper must be executable by other users of /Applications.
    umask 022
    install -m 755 "${3:?Pass the standalone TortoUpdater binary}" "$helper"
    xcrun strip "$helper"
    # Sign inside out. The extracted tool must retain its own identity.
    codesign --force "${signing[@]}" --identifier "$helper_id" "$helper"
    codesign --force "${signing[@]}" "$app"
    codesign --verify --strict -R '=identifier "org.tortotech.torto.updater"' "$helper"
    codesign --verify --deep --strict --verbose=2 "$app"
    codesign --display -r- "$app"
    ;;
  sign-dmg)
    dmg="${2:?Pass the DMG path}"
    if [[ -n "$identity" ]]; then
      [[ "$identity" == "Developer ID Application: "* && -f "$marker" && -f "$keychain" ]] || {
        echo "Import the configured Developer ID certificate before signing DMG." >&2
        exit 1
      }
      codesign --force --timestamp --keychain "$keychain" --sign "$identity" "$dmg"
      codesign --verify --verbose=2 "$dmg"
    elif [[ "${MACOS_REQUIRE_SIGNED_RELEASE:-0}" == "1" ]]; then
      echo "Release DMG signing requires Developer ID credentials." >&2
      exit 1
    fi
    ;;
  notarize)
    artifact="${2:?Pass the .app or .dmg path to notarize}"
    key_b64="${MACOS_NOTARY_KEY_P8_BASE64:-}"
    key_id="${MACOS_NOTARY_KEY_ID:-}"
    issuer_id="${MACOS_NOTARY_ISSUER_ID:-}"
    if [[ -z "$key_b64" || -z "$key_id" || -z "$issuer_id" ]]; then
      if [[ "${MACOS_REQUIRE_SIGNED_RELEASE:-0}" == "1" ]]; then
        echo "Release notarization requires MACOS_NOTARY_KEY_P8_BASE64, MACOS_NOTARY_KEY_ID, and MACOS_NOTARY_ISSUER_ID." >&2
        exit 1
      fi
      echo "Notarization secrets are not configured; skipping notarization."
      exit 0
    fi
    notary_key="$RUNNER_TEMP/torto-notary-key.p8"
    notary_zip="$RUNNER_TEMP/torto-notary-submit.zip"
    trap 'rm -f "$notary_key" "$notary_zip"' EXIT
    printf '%s' "$key_b64" | base64 --decode > "$notary_key"
    submit_path="$artifact"
    if [[ -d "$artifact" ]]; then
      ditto -c -k --keepParent "$artifact" "$notary_zip"
      submit_path="$notary_zip"
    fi
    submit_json="$(xcrun notarytool submit "$submit_path" \
      --key "$notary_key" \
      --key-id "$key_id" \
      --issuer "$issuer_id" \
      --output-format json)"
    printf '%s\n' "$submit_json"
    submission_id="$(python3 -c 'import json, sys; print(json.load(sys.stdin)["id"])' <<< "$submit_json")"
    notary_status=""
    for attempt in 1 2 3 4 5; do
      set +e
      wait_json="$(xcrun notarytool wait "$submission_id" \
        --key "$notary_key" \
        --key-id "$key_id" \
        --issuer "$issuer_id" \
        --output-format json)"
      wait_rc=$?
      set -e
      if [[ "$wait_rc" -eq 0 ]]; then
        printf '%s\n' "$wait_json"
        notary_status="$(python3 -c 'import json, sys; print(json.load(sys.stdin).get("status", ""))' <<< "$wait_json")"
        break
      fi
      echo "notarytool wait failed (attempt $attempt/5, exit $wait_rc); retrying in 15s..." >&2
      sleep 15
    done
    if [[ "$notary_status" != "Accepted" ]]; then
      echo "Notarization failed with status: ${notary_status:-unknown}" >&2
      xcrun notarytool log "$submission_id" \
        --key "$notary_key" \
        --key-id "$key_id" \
        --issuer "$issuer_id" >&2 || true
      exit 1
    fi
    xcrun stapler staple "$artifact"
    xcrun stapler validate "$artifact"
    ;;
  cleanup)
    if [[ -f "$marker" ]]; then
      security delete-keychain "$keychain"
      rm -f "$marker"
    fi
    ;;
  *)
    echo "Usage: $0 import | sign APP HELPER | sign-dmg DMG | notarize PATH | cleanup" >&2
    exit 2
    ;;
esac
