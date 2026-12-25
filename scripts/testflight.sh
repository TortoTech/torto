#!/usr/bin/env bash
# Run only in an ephemeral GitHub-hosted macOS job.
set -euo pipefail
umask 077
[[ "${GITHUB_ACTIONS:-}" == true && "${GITHUB_REF:-}" == refs/heads/main ]]
[[ "$BUILD_NUMBER" =~ ^[1-9][0-9]{0,3}$ ]]
version="$(python3 scripts/release_version.py version --tag "$RELEASE_TAG")"
version="${version%%-*}"
bundle=org.tortotech.torto
tmp="$(mktemp -d "$RUNNER_TEMP/ios-signing.XXXXXX")"
keychain="$tmp/ios.keychain-db"
profile=""
cleanup() {
  if [[ -f "$keychain" ]]; then security delete-keychain "$keychain" || true; fi
  if [[ -n "$profile" ]]; then rm -f "$profile"; fi
  rm -rf "$tmp"
}
trap cleanup EXIT
ipa="$RUNNER_TEMP/TestFlight/Torto.ipa"

case "$1" in
  check|upload)
    : "${ASC_ISSUER_ID:?Missing App Store Connect issuer}" "${ASC_KEY_ID:?Missing key ID}" "${ASC_KEY_P8_BASE64:?Missing API key}"
    [[ "$ASC_KEY_ID" =~ ^[A-Za-z0-9]+$ ]]
    export API_PRIVATE_KEYS_DIR="$tmp"
    printf %s "$ASC_KEY_P8_BASE64" | base64 -D > "$tmp/AuthKey_$ASC_KEY_ID.p8"
    unset ASC_KEY_P8_BASE64
    if [[ "$1" == check ]]; then
      # Check the app record before building. Never log the JWT or Apple's response body.
      ruby - "$bundle" <<'RUBY'
require "openssl"
require "net/http"
require "json"
require "base64"
def encode(bytes)
  Base64.urlsafe_encode64(bytes, padding: false)
end
id = ENV.fetch("ASC_KEY_ID")
key = OpenSSL::PKey.read(File.read(File.join(ENV.fetch("API_PRIVATE_KEYS_DIR"), "AuthKey_#{id}.p8")))
now = Time.now.to_i
header = encode({alg: "ES256", kid: id, typ: "JWT"}.to_json)
payload = encode({iss: ENV.fetch("ASC_ISSUER_ID"), iat: now, exp: now+300, aud: "appstoreconnect-v1"}.to_json)
data = "#{header}.#{payload}"
signature = OpenSSL::ASN1.decode(key.sign("SHA256", data)).value.map { |v| v.value.to_s(2).rjust(32, "\0") }.join
url = URI("https://api.appstoreconnect.apple.com/v1/apps")
url.query = URI.encode_www_form({"filter[bundleId]" => ARGV[0], "fields[apps]" => "bundleId"})
request = Net::HTTP::Get.new(url)
request["Authorization"] = "Bearer #{data}.#{encode(signature)}"
response = Net::HTTP.start(url.host, url.port, use_ssl: true) { |http| http.request(request) }
abort "App Store Connect API access failed (HTTP #{response.code})" unless response.code == "200"
abort "Torto app record unavailable to this API key" unless JSON.parse(response.body)["data"].any? { |app| app["attributes"]["bundleId"] == ARGV[0] }
puts "App Store Connect found #{ARGV[0]}"
RUBY
    else
      test -s "$ipa"
      xcrun altool --upload-package "$ipa" --api-key "$ASC_KEY_ID" --api-issuer "$ASC_ISSUER_ID" --wait
    fi
    ;;
  archive)
    printf %s "$IOS_APP_STORE_PROFILE_BASE64" | base64 -D > "$tmp/profile.mobileprovision"
    security cms -D -i "$tmp/profile.mobileprovision" > "$tmp/profile.plist"
    team="$(plutil -extract TeamIdentifier.0 raw "$tmp/profile.plist")"
    uuid="$(plutil -extract UUID raw "$tmp/profile.plist")"
    test "$(plutil -extract Entitlements.application-identifier raw "$tmp/profile.plist")" = "$team.$bundle"
    test "$(plutil -extract Entitlements.beta-reports-active raw "$tmp/profile.plist")" = true
    profiles="$HOME/Library/Developer/Xcode/UserData/Provisioning Profiles"
    mkdir -p "$profiles"
    test ! -e "$profiles/$uuid.mobileprovision"
    profile="$profiles/$uuid.mobileprovision"
    cp "$tmp/profile.mobileprovision" "$profile"
    password="$(openssl rand -hex 32)"
    security create-keychain -p "$password" "$keychain"
    security set-keychain-settings -lut 7200 "$keychain"
    security unlock-keychain -p "$password" "$keychain"
    security list-keychains -d user -s "$keychain" "$HOME/Library/Keychains/login.keychain-db"
    printf %s "$IOS_DISTRIBUTION_P12_BASE64" | base64 -D > "$tmp/distribution.p12"
    security import "$tmp/distribution.p12" -k "$keychain" -P "$IOS_DISTRIBUTION_P12_PASSWORD" -T /usr/bin/codesign -T /usr/bin/security
    unset IOS_DISTRIBUTION_P12_BASE64 IOS_DISTRIBUTION_P12_PASSWORD IOS_APP_STORE_PROFILE_BASE64
    security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$password" "$keychain" >/dev/null
    security find-identity -v -p codesigning "$keychain" | grep -q 'Apple Distribution:'
    archive="$RUNNER_TEMP/Torto.xcarchive"
    xcodebuild -project apps/ios/Torto.xcodeproj -scheme Torto -configuration AppStore \
      -destination 'generic/platform=iOS' -archivePath "$archive" -quiet archive \
      "DEVELOPMENT_TEAM=$team" "PROVISIONING_PROFILE_SPECIFIER=$uuid" CODE_SIGN_STYLE=Manual \
      CODE_SIGN_IDENTITY="Apple Distribution" "CURRENT_PROJECT_VERSION=$BUILD_NUMBER" "MARKETING_VERSION=$version"
    python3 - "$tmp/export.plist" "$team" "$uuid" "$bundle" <<'PY'
import plistlib, sys
path, team, profile, bundle = sys.argv[1:]
with open(path, "wb") as f:
    plistlib.dump(dict(method="app-store-connect", destination="export", teamID=team,
        signingStyle="manual", signingCertificate="Apple Distribution",
        provisioningProfiles={bundle: profile}, manageAppVersionAndBuildNumber=False), f)
PY
    xcodebuild -exportArchive -archivePath "$archive" -exportOptionsPlist "$tmp/export.plist" -exportPath "$RUNNER_TEMP/TestFlight"
    ditto -x -k "$ipa" "$tmp/export"
    app="$tmp/export/Payload/Torto.app"
    codesign --verify --deep --strict "$app"
    test "$(plutil -extract CFBundleShortVersionString raw "$app/Info.plist")" = "$version"
    test "$(plutil -extract CFBundleVersion raw "$app/Info.plist")" = "$BUILD_NUMBER"
    test "$(plutil -extract CFBundleIdentifier raw "$app/Info.plist")" = "$bundle"
    echo "Verified $bundle $version ($BUILD_NUMBER)"
    ;;
  *) exit 2 ;;
esac
