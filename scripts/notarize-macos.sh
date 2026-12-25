#!/bin/sh
set -eu

project_dir=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
app_path=${MUX_APP_PATH:-$project_dir/target/Mux.app}
architecture=${MUX_ARCHITECTURE:-$(uname -m)}
version=$(cargo pkgid --manifest-path "$project_dir/Cargo.toml" -p mux)
version=${version##*#}
version=${version##*@}
archive_name=${MUX_ARCHIVE_NAME:-Mux-$version-macos-$architecture}
distribution_dir=${MUX_DISTRIBUTION_DIR:-$project_dir/dist}
notary_profile=${MUX_NOTARY_PROFILE:-mux-notary}

if [ ! -d "$app_path" ]; then
  echo "missing app bundle: $app_path (run scripts/bundle-macos.sh first)" >&2
  exit 1
fi

# Verify Hardened Runtime + non-adhoc Developer ID signature before uploading.
codesign --verify --deep --strict --verbose=2 "$app_path"
if ! codesign -dv --verbose=4 "$app_path" 2>&1 | grep -Fq 'flags=0x10000(runtime)'; then
  echo "app bundle is not signed with Hardened Runtime (--options runtime)" >&2
  exit 1
fi

mkdir -p "$distribution_dir"
submit_zip=$(mktemp "${TMPDIR:-/tmp}/mux-notary-submit.XXXXXX.zip")
trap 'rm -f "$submit_zip"' EXIT HUP INT TERM

ditto -c -k --sequesterRsrc --keepParent "$app_path" "$submit_zip"

echo "Submitting $app_path to Apple notarization service (profile: $notary_profile)..."
xcrun notarytool submit "$submit_zip" \
  --keychain-profile "$notary_profile" \
  --wait

echo "Stapling notarization ticket to $app_path..."
xcrun stapler staple "$app_path"
xcrun stapler validate "$app_path"

echo "Assessing Gatekeeper acceptance..."
spctl --assess --type execute --verbose=4 "$app_path"

# Repackage the stapled .app bundle into the final release archive + sha256.
archive_path="$distribution_dir/$archive_name.zip"
checksum_path="$archive_path.sha256"
rm -f "$archive_path" "$checksum_path"
ditto -c -k --sequesterRsrc --keepParent "$app_path" "$archive_path"
(cd "$distribution_dir" && shasum -a 256 "$archive_name.zip" > "$archive_name.zip.sha256")

echo "$archive_path"
echo "$checksum_path"
