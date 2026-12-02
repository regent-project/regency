#!/bin/sh
# Points the web client at api: REGENCY_API_URL (empty = same origin,
# e.g. when a reverse proxy routes /regency.v1.Regency/ to api).
set -eu
url="${REGENCY_API_URL:-}"
escaped=$(printf '%s' "$url" | sed 's/[&|\\]/\\&/g')
sed -i "s|<meta name=\"regency-api\" content=\"[^\"]*\"|<meta name=\"regency-api\" content=\"$escaped\"|" \
  /usr/share/nginx/html/index.html
echo "regency web client: api = ${url:-same origin}"
