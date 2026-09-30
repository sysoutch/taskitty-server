[CmdletBinding()]
param(
    # The supplied Debian host that already runs Taskitty Server behind its
    # Traefik proxy. Override it only for a different storage host.
    [string]$ServerHost = "95.179.186.236",

    # Leave blank to be asked at runtime. Fresh Debian cloud instances commonly
    # use root; a sudo-capable deploy user is also supported.
    [string]$SshUser,

    # Public app domain. The object store's S3 API is routed by Traefik at
    # assets.<Domain>, the same host the embedded minio service uses.
    [string]$Domain = "taskitty.urage.net",

    # Optional path to the private key passed to OpenSSH.
    [string]$IdentityFile,

    # Print the target only; do not open an SSH connection.
    [switch]$WhatIf
)

$ErrorActionPreference = "Stop"

function Require-Command([string]$Name) {
    if (-not (Get-Command $Name -ErrorAction SilentlyContinue)) {
        throw "Required command '$Name' was not found. Install Windows OpenSSH, then retry."
    }
}

if ([string]::IsNullOrWhiteSpace($SshUser)) {
    $SshUser = Read-Host "SSH user [root]"
    if ([string]::IsNullOrWhiteSpace($SshUser)) { $SshUser = "root" }
}
if ($Domain -notmatch '^(?=.{1,253}$)([a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?\.)+[a-zA-Z]{2,63}$') {
    throw "Domain must be a normal DNS name. An IP address cannot receive Traefik's public HTTPS certificate."
}
if ($SshUser -notmatch '^[a-zA-Z_][a-zA-Z0-9_-]*$') {
    throw "SshUser contains unsupported characters."
}

Require-Command "ssh.exe"

$assetsHost = "assets." + $Domain.ToLowerInvariant()
$target = "$SshUser@$ServerHost"

if ($WhatIf) {
    Write-Host "WhatIf: would deploy a standalone MinIO to $target at ~/minio, routed by Traefik at https://$assetsHost."
    return
}

$sshArgs = @()
if ($IdentityFile) {
    $resolvedKey = (Resolve-Path -LiteralPath $IdentityFile).Path
    $sshArgs += "-i", $resolvedKey
}

# Everything is generated on the server, so no archive transfer is needed. The
# payload carries one placeholder (__ASSETS_HOST__) and travels base64-encoded
# so PowerShell quoting cannot corrupt it.
$remoteScript = @'
set -eu
# Standalone MinIO object store next to the Taskitty deployment. It lives in
# its own compose project (~/minio) so attachment bytes survive app redeploys,
# and joins the host's existing Traefik proxy exactly like the embedded minio
# service: external "traefik" network, web-secure entrypoint, default cert
# resolver. Only the S3 API is routed; the console port is never published.
deploy_dir="$HOME/minio"
assets_host=__ASSETS_HOST__
app_net="taskitty-global-data-service_private"

if ! command -v docker >/dev/null 2>&1 || ! docker compose version >/dev/null 2>&1; then
  echo "Docker Engine with the Compose plugin is required on this host." >&2
  exit 1
fi
if ! docker network inspect traefik >/dev/null 2>&1; then
  echo 'External Docker network "traefik" not found. Deploy Taskitty first (or start its Traefik proxy).' >&2
  exit 1
fi

mkdir -p "$deploy_dir"
cd "$deploy_dir"

if [ ! -f .env ]; then
  umask 077
  cat > .env <<EOF
MINIO_ROOT_USER=$(openssl rand -hex 10)
MINIO_ROOT_PASSWORD=$(openssl rand -hex 20)
EOF
  echo "Created $deploy_dir/.env with fresh MinIO root credentials (shown nowhere else)."
else
  echo "Keeping existing $deploy_dir/.env."
fi

# Refreshed on every run so label and image updates ship with the script. The
# quoted heredoc keeps ${...} and backticks literal; PowerShell already filled
# in __ASSETS_HOST__ above.
cat > compose.yaml <<'EOF'
services:
  minio:
    image: minio/minio:latest
    container_name: taskitty-minio
    restart: unless-stopped
    command: server /data --console-address ":9001"
    environment:
      MINIO_ROOT_USER: ${MINIO_ROOT_USER:?set MINIO_ROOT_USER in .env}
      MINIO_ROOT_PASSWORD: ${MINIO_ROOT_PASSWORD:?set MINIO_ROOT_PASSWORD in .env}
    volumes:
      - minio-data:/data
    healthcheck:
      test: ["CMD", "mc", "ready", "local"]
      interval: 5s
      timeout: 3s
      retries: 20
    labels:
      traefik.enable: "true"
      traefik.docker.network: traefik
      traefik.http.routers.minio-assets.rule: Host(`__ASSETS_HOST__`)
      traefik.http.routers.minio-assets.entrypoints: web-secure
      traefik.http.routers.minio-assets.tls: "true"
      traefik.http.routers.minio-assets.tls.certresolver: default
      traefik.http.services.minio-assets.loadbalancer.server.port: "9000"
    networks: [traefik]

volumes:
  minio-data:

networks:
  traefik:
    external: true
EOF

docker compose up -d

# Wait for the healthcheck before reporting success (60 x 2s = 120s).
status=starting
for _ in $(seq 1 60); do
  status=$(docker inspect --format '{{.State.Health.Status}}' taskitty-minio)
  if [ "$status" = healthy ]; then break; fi
  sleep 2
done
if [ "$status" != healthy ]; then
  echo "MinIO did not become healthy in time (last status: $status). Check: docker logs taskitty-minio" >&2
  exit 1
fi

# If the Taskitty app is deployed on this host, share its private network so
# the app can reach the store at http://taskitty-minio:9000.
shared=""
if docker network inspect "$app_net" >/dev/null 2>&1; then
  if docker inspect --format '{{range $name, $conf := .Networks}}{{$name}} {{end}}' taskitty-minio | grep -q "$app_net"; then
    echo "taskitty-minio is already connected to $app_net."
  else
    docker network connect "$app_net" taskitty-minio
    echo "Connected taskitty-minio to $app_net (internal endpoint http://taskitty-minio:9000)."
  fi
  shared=1
fi

# Prove the generated credentials work against the S3 API. The one-shot
# container is hidden from Traefik so it cannot shadow the assets router while
# it runs.
set -a; . ./.env; set +a
docker run --rm --network traefik --label traefik.enable=false minio/minio:latest \
  mc alias set local http://taskitty-minio:9000 "$MINIO_ROOT_USER" "$MINIO_ROOT_PASSWORD" >/dev/null
echo "S3 API verified with the credentials in $deploy_dir/.env."

if docker ps --format '{{.Names}}' | grep -q '^taskitty-global-data-service-minio-'; then
  cat <<WARN

WARNING: the embedded Taskitty MinIO is still running and serves the same
assets host through its own Traefik router. While both are up, presigned
browser requests may hit either store. To finish the switch-over on this host:
  1. docker compose -f ~/taskitty-global-data-service/compose.yaml stop minio
  2. In ~/taskitty-global-data-service/.env point the app at this store:
       MINIO_ENDPOINT=http://taskitty-minio:9000
       MINIO_PUBLIC_ENDPOINT=https://$assets_host
       MINIO_ACCESS_KEY=<MINIO_ROOT_USER from ~/minio/.env>
       MINIO_SECRET_KEY=<MINIO_ROOT_PASSWORD from ~/minio/.env>
     then restart the app container.
  3. Remove the embedded "minio" service (and its depends_on entry) from this
     repository's compose.yaml before the next app deployment, or the embedded
     router returns with it.

WARN
fi

echo ""
echo "MinIO deployment complete."
echo "  Public endpoint : https://$assets_host (Traefik; needs public DNS + TLS)"
if [ -n "$shared" ]; then echo "  Internal endpoint : http://taskitty-minio:9000 (Taskitty private network)"; fi
echo "  Credentials     : $deploy_dir/.env"
echo "Next: make sure DNS for $assets_host resolves publicly so Traefik can issue its certificate."
'@

$remoteScript = $remoteScript.Replace("__ASSETS_HOST__", $assetsHost).Replace("`r`n", "`n")
# Bash treats CRLF within control lines as syntax, so force the transmitted
# payload to Unix newlines even when this PowerShell file is edited on Windows.
$encodedScript = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($remoteScript))

Write-Host "Deploying standalone MinIO on $target..."
& ssh.exe @sshArgs $target "printf '%s' '$encodedScript' | base64 -d | bash"
if ($LASTEXITCODE -ne 0) { throw "Remote MinIO deployment failed with exit code $LASTEXITCODE." }
