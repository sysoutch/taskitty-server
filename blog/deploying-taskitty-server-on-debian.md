# Self-hosting Taskitty on Debian with Docker, Traefik, PostgreSQL, and MinIO

*Draft blog post*

Taskitty Server turns a Debian machine into a shared workspace service. The
deployment described here keeps PostgreSQL private, uses an existing Traefik
instance for HTTPS, and runs MinIO separately so attachment data survives app
rebuilds. The examples follow the scripts in this repository; use the scripts
instead of copying production secrets into a local file.

## Start with DNS and the reverse proxy

Choose an app hostname and an S3 hostname, for example
`taskitty.example.net` and `s3.taskitty.example.net`. Point both DNS records at
the Debian server and make sure the server's existing Traefik network is
available. Traefik owns ports 80 and 443 and obtains the TLS certificates, so
both names need to resolve before the first public request.

The app publishes only its HTTPS route. PostgreSQL stays on the Compose
private network, and the MinIO console is not published. Browsers use the S3
hostname for presigned attachment URLs; the app uses a Docker hostname for
server-to-server traffic.

## Deploy the object store

From the Taskitty suite checkout on Windows, deploy the standalone MinIO
service with the repository script:

```powershell
.\taskitty-server\scripts\deploy-minio.ps1 -Domain taskitty.example.net
```

The script creates a separate Compose project under the SSH user's home,
generates MinIO credentials on the server on first use, preserves them on later
runs, waits for the health check, and verifies the S3 API. It uses the existing
Traefik network for the public `s3` route. When Taskitty's private network is
already present, it connects MinIO there too. Inspect the network attachments
before manually running `docker network connect`; Docker reports an error if
the endpoint is already connected. On a fresh host, if MinIO is deployed before
the app creates its private network, rerun this script after the app deployment
so MinIO can join that network.

Keep the generated credentials on the server. The app's `.env` needs the same
access key and secret under `MINIO_ACCESS_KEY` and `MINIO_SECRET_KEY`, with
`MINIO_ENDPOINT=http://taskitty-minio:9000` and
`MINIO_PUBLIC_ENDPOINT=https://s3.taskitty.example.net`.

## Deploy the app

Run the deployment script from the suite checkout:

```powershell
.\taskitty-server\scripts\deploy-debian.ps1 -Domain taskitty.example.net
```

It packages only `taskitty-server`, excludes `.env`, uploads the archive, and
builds the Linux image on Debian. The server-side `.env` is generated on first
deployment and preserved on subsequent deployments. The build uses a Node
stage for the browser client and a Rust stage for the API, then copies the web
assets and binary into a smaller Debian runtime image with CA certificates.

The AWS SDK client must set a behavior version and use path-style S3 addressing.
The latter is easy to miss: `endpoint_url` by itself does not guarantee
path-style requests. With virtual-host addressing, a bucket name can be
prepended to the hostname. Docker knows `taskitty-minio`, but it does not know
`taskitty-attachments.taskitty-minio`. Calling
`.force_path_style(true)` keeps the bucket in the path for both internal calls
and public presigned URLs. A numeric IP may appear to fix this because the SDK
does not add a bucket prefix to an IP endpoint, but container IPs can change;
keep the service hostname and configure path-style addressing in the client.

MinIO's server-level CORS origin is set to the app's HTTPS origin. Do not rely
on `PutBucketCors` for this MinIO build; configure CORS at the server and verify
browser requests against the actual upload flow.

## Check the deployment in layers

Start with the app process and its health route:

```sh
docker compose ps app
curl -fsS https://taskitty.example.net/health
```

An `Up` container and `{"status":"ok"}` response confirm the API is serving
over HTTPS. They do not prove MinIO access. From the app's private Docker
network, use the AWS CLI container to call `s3api head-bucket` with the
credentials from the server-side `.env`. Then run a temporary put/get/delete
round trip and compare the downloaded bytes. The exact safe commands are in
[`docs/debian-minio-findings.md`](../docs/debian-minio-findings.md).

Finally, test the browser path: upload an attachment in Taskitty and then
download it. The browser should use the public `s3` hostname and succeed under
the app origin. That last step checks presigned URLs and CORS as well as the
underlying object store.

## Keep backups together

Back up PostgreSQL and MinIO data together. A workspace snapshot can refer to
attachment objects by content-addressed key; restoring only the database may
leave metadata pointing to missing bytes. Keep the server-side `.env` secret,
and document a recovery procedure for restoring both persistent volumes.

The key lesson from this deployment was to validate each layer separately:
Docker DNS, S3 bucket addressing, app startup, HTTPS routing, and browser CORS
are different checks. A healthy HTTP endpoint is a good milestone, but the
attachment put/get round trip is what proves the S3 data path.
