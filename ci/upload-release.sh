#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

set -euo pipefail

if [[ $# != 1 || ! -d $1 ]]; then
  echo "Usage: $0 UPDATES_DIR" >&2
  exit 1
fi
: "${DOWNLOAD_BUCKET:?}" "${TAG:?}"
prefix="tauminus/$TAG/"

# One key is enough to refuse the upload. Only a complete, empty page is safe.
empty=$(aws s3api list-objects-v2 --bucket "$DOWNLOAD_BUCKET" --prefix "$prefix" \
  --max-keys 1 --no-paginate --query 'KeyCount == `0` && IsTruncated == `false`' --output json)
if [[ $empty != true ]]; then
  echo "Cannot confirm s3://$DOWNLOAD_BUCKET/$prefix is empty. Refusing to upload." >&2
  exit 1
fi

# R2 does not support every optional checksum sent by the AWS CLI.
export AWS_REQUEST_CHECKSUM_CALCULATION=when_required
shopt -s failglob dotglob
for file in "$1"/*; do
  # Another writer may have created this key since the listing.
  key="$prefix${file##*/}"
  aws s3api put-object --bucket "$DOWNLOAD_BUCKET" --key "$key" \
    --body "$file" --if-none-match '*' \
    --cache-control 'public, max-age=31536000, immutable' >/dev/null
  stored=$(aws s3api head-object --bucket "$DOWNLOAD_BUCKET" --key "$key" \
    --query ContentLength --output text)
  size=$(stat -c %s "$file")
  if [[ $stored != "$size" ]]; then
    echo "$key has $stored bytes in the bucket, expected $size" >&2
    exit 1
  fi
done
