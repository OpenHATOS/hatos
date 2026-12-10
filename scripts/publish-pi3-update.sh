#!/usr/bin/env bash
# Publish a release and its pre-signed channel pointer to the public R2 origin.
set -euo pipefail

if [[ $# != 2 ]]; then
    echo 'usage: publish-pi3-update.sh RELEASE.hrel CHANNEL.json' >&2
    exit 2
fi

bundle=$1
channel=$2
origin=https://updates.openhatos.org
bucket=hatos-updates

# The metadata is signed offline. Check that these are the bytes it describes.
payload=$(jq -er '.payload' -- "$channel")
layout=$(jq -er '(.layout // "ab1") | strings' <<< "$payload")
if [[ $layout != ab1 && $layout != ab2 ]]; then
    echo 'Invalid channel layout' >&2
    exit 1
fi
channel_path="channels/demo/rpi3b/$layout.json"
generation=$(jq -er '.generation | numbers' <<< "$payload")
digest=$(jq -er '.bundle_sha256 | strings' <<< "$payload")
size=$(jq -er '.bundle_len | numbers' <<< "$payload")
expires=$(jq -er '.expires_unix | numbers' <<< "$payload")
if [[ ! $generation =~ ^[1-9][0-9]*$ || ! $digest =~ ^[0-9a-f]{64}$ \
    || ! $size =~ ^[1-9][0-9]*$ || ! $expires =~ ^[1-9][0-9]*$ ]]; then
    echo 'Invalid signed channel fields' >&2
    exit 1
fi
if (( expires <= $(date +%s) )); then
    echo 'The channel pointer has expired' >&2
    exit 1
fi
actual=$(sha256sum < "$bundle")
if [[ ${actual%% *} != "$digest" || $(stat -c '%s' -- "$bundle") != "$size" ]]; then
    echo 'The bundle bytes do not match the channel' >&2
    exit 1
fi

path="releases/rpi3b/$layout/$generation/$digest.hrel"
url="$origin/$path"
probe=$(mktemp -d)
trap 'rm -rf -- "$probe"' EXIT

# Reuse a published object on retry. Its digest and range must still verify.
status=$(curl -sS --max-time 30 --output /dev/null --write-out '%{http_code}' --head "$url")
case $status in
    200) ;;
    404)
        wrangler r2 object put "$bucket/$path" --remote --file "$bundle" \
            --content-type application/octet-stream --cache-control 'public, max-age=31536000, immutable'
        ;;
    *) echo "Unexpected HTTP $status for $url" >&2; exit 1 ;;
esac
status=$(curl -fsS --max-time 30 --range 0-0 --dump-header "$probe/headers" \
    --output "$probe/byte" --write-out '%{http_code}' "$url")
if [[ $status != 206 || $(stat -c '%s' "$probe/byte") != 1 ]] \
    || ! tr -d '\r' < "$probe/headers" | grep -Eiq "^content-range: bytes 0-0/$size$"; then
    echo 'The public origin did not return the expected byte range' >&2
    exit 1
fi
actual=$(curl -fsS --max-time 600 "$url" | sha256sum)
if [[ ${actual%% *} != "$digest" ]]; then
    echo 'The public release failed digest verification' >&2
    exit 1
fi

# Never move this pointer before verifying that the immutable target is reachable.
wrangler r2 object put "$bucket/$channel_path" --remote --file "$channel" \
    --content-type application/json --cache-control no-store
curl -fsS --max-time 30 -H 'Cache-Control: no-cache' "$origin/$channel_path" --output "$probe/channel"
cmp -- "$channel" "$probe/channel"
printf 'Published %s and verified %s\n' "$origin/$channel_path" "$url"
