# Debian deployment findings: Taskitty Server and MinIO

Updated 2026-10-01. This note records the deployment failure, the fix, the
recovered service status, and the next checks for S3 object storage.

## Findings

The app initially restarted during startup while preparing the
`taskitty-attachments` bucket. Its AWS SDK error reported a DNS lookup failure.
The `.env` value was `MINIO_ENDPOINT=http://taskitty-minio:9000`; MinIO and the
app were configured for the same Docker network, and a separate container on
that network resolved `taskitty-minio` successfully. A one-off app run using
MinIO's IP started, while a hostname endpoint failed.

The issue was S3 bucket addressing. Setting an endpoint URL does not itself
force path-style requests. Without explicit path-style configuration, the SDK
can put the bucket name in the hostname (`taskitty-attachments.taskitty-minio`),
which is not the Docker service name. `ObjectStore` now sets
`.force_path_style(true)` for both its internal client and its public
presigning client. The hostname stays `taskitty-minio`, and the bucket remains
in the URL path. Do not replace the service hostname with a container IP; Docker
may assign a different address when MinIO is recreated.

After deploying the fix, the reported server state was:

- `docker compose ps app`: `Up 6 minutes`;
- `curl -fsS https://taskitty.urage.net/health`: `{"status":"ok"}`.

That verifies the API process and HTTPS route are working. It does not yet
verify S3 bucket access, object writes/reads, presigned URLs, or browser CORS.

## Check bucket access from the app's Docker network

Run on the Debian server:

```sh
cd /home/rainer/taskitty-global-data-service
set -a
. ./.env
set +a

bucket="${MINIO_BUCKET:-taskitty-attachments}"
region="${MINIO_REGION:-us-east-1}"
aws_config="$(mktemp)"
cat > "$aws_config" <<EOF
[default]
region = $region
s3 =
  addressing_style = path
EOF
trap 'rm -f "$aws_config"' EXIT

docker run --rm --network taskitty-global-data-service_private \
  -v "$aws_config:/tmp/aws-config:ro" \
  -e AWS_CONFIG_FILE=/tmp/aws-config \
  -e AWS_ACCESS_KEY_ID="$MINIO_ACCESS_KEY" \
  -e AWS_SECRET_ACCESS_KEY="$MINIO_SECRET_KEY" \
  amazon/aws-cli:2.37.6 s3api head-bucket \
  --endpoint-url "$MINIO_ENDPOINT" \
  --bucket "$bucket" --region "$region"
```

Exit code 0 means the S3 API answered and these credentials can access the
bucket. `head-bucket` normally prints no output on success. If it fails, check
that `taskitty-minio` is attached to the private network and compare the app's
`MINIO_ACCESS_KEY`/`MINIO_SECRET_KEY` with `MINIO_ROOT_USER`/
`MINIO_ROOT_PASSWORD` in `~/minio/.env`; never paste those values into logs or
Taskitty comments.

## Verify S3 put, get, and delete

This smoke test writes a uniquely named temporary object, downloads it, compares
the bytes, and removes it on exit. It uses a temporary directory and does not
alter existing objects:

```sh
set -eu
cd /home/rainer/taskitty-global-data-service
set -a
. ./.env
set +a

bucket="${MINIO_BUCKET:-taskitty-attachments}"
region="${MINIO_REGION:-us-east-1}"
key="healthcheck/s3-$(date -u +%Y%m%dT%H%M%SZ)-$$"
probe_dir="$(mktemp -d)"
printf 'Taskitty S3 round-trip check\n' > "$probe_dir/source.txt"
cat > "$probe_dir/aws-config" <<EOF
[default]
region = $region
s3 =
  addressing_style = path
EOF

aws_s3() {
  docker run --rm --network taskitty-global-data-service_private \
    -e AWS_ACCESS_KEY_ID="$MINIO_ACCESS_KEY" \
    -e AWS_SECRET_ACCESS_KEY="$MINIO_SECRET_KEY" \
    -v "$probe_dir:/probe" \
    -e AWS_CONFIG_FILE=/probe/aws-config \
    amazon/aws-cli:2.37.6 "$@"
}

cleanup() {
  aws_s3 s3api delete-object --bucket "$bucket" --key "$key" \
    --endpoint-url "$MINIO_ENDPOINT" --region "$region" >/dev/null 2>&1 || true
  rm -rf "$probe_dir"
}
trap cleanup EXIT

aws_s3 s3api put-object --bucket "$bucket" --key "$key" \
  --body /probe/source.txt --endpoint-url "$MINIO_ENDPOINT" --region "$region"
aws_s3 s3api get-object --bucket "$bucket" --key "$key" \
  /probe/downloaded.txt --endpoint-url "$MINIO_ENDPOINT" --region "$region"
cmp "$probe_dir/source.txt" "$probe_dir/downloaded.txt"
echo 'S3 put/get verified; the temporary object will be deleted.'
```

The AWS CLI config explicitly selects path-style addressing so its test uses
the same `/<bucket>/<key>` URL shape as the app. The cleanup trap attempts to
delete the test object even if the download or comparison fails. Confirm the
final `cmp` succeeds and the success message appears. If interrupted before
cleanup, remove only the matching
`healthcheck/s3-*` test object with `s3api delete-object` after inspecting its
key.

## Verify browser-facing uploads

The S3 API endpoint and the internal Docker endpoint are separate checks. After
the private bucket round trip succeeds:

1. Confirm `https://s3.taskitty.urage.net/minio/health/live` responds over
   HTTPS.
2. In Taskitty, upload an attachment to a workspace, then download/open it.
3. In the browser's Network panel, confirm the presigned request goes to
   `s3.taskitty.urage.net`, the upload returns success, and the download
   returns the uploaded bytes. A browser CORS error means the server-level
   `MINIO_API_CORS_ALLOW_ORIGIN` or allowed request headers/methods need review;
   it is distinct from the app's `/health` result.

## Useful diagnostics

```sh
cd /home/rainer/taskitty-global-data-service
docker compose ps app
docker compose logs --since=10m --tail=100 app
docker inspect taskitty-minio --format '{{json .NetworkSettings.Networks}}'
```

The app should remain `Up`; logs should not show `could not prepare MinIO
bucket`. When debugging Docker DNS, run probes from the app's private network.
A DNS lookup of only `taskitty-minio` does not detect accidental bucket-prefixed
virtual-host requests; the explicit path-style setting prevents those requests.
