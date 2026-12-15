[CmdletBinding()]
param(
    # This is the supplied Debian host. Override it only for a replacement host.
    [string]$ServerHost = "95.179.186.236",

    # Leave blank to be asked at runtime. Fresh Debian cloud instances commonly
    # use root; a sudo-capable deploy user is also supported.
    [string]$SshUser,

    # Override for a different deployment. Caddy needs a DNS name for trusted TLS.
    [string]$Domain = "taskitty.urage.net",

    # Optional path to the private key passed to OpenSSH.
    [string]$IdentityFile,

    # Print the target and local package only; do not open an SSH connection.
    [switch]$WhatIf
)

$ErrorActionPreference = "Stop"

function Require-Command([string]$Name) {
    if (-not (Get-Command $Name -ErrorAction SilentlyContinue)) {
        throw "Required command '$Name' was not found. Install Windows OpenSSH and bsdtar, then retry."
    }
}

if ([string]::IsNullOrWhiteSpace($SshUser)) {
    $SshUser = Read-Host "SSH user [root]"
    if ([string]::IsNullOrWhiteSpace($SshUser)) { $SshUser = "root" }
}
if ($Domain -notmatch '^(?=.{1,253}$)([a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?\.)+[a-zA-Z]{2,63}$') {
    throw "Domain must be a normal DNS name. An IP address cannot receive Caddy's public HTTPS certificate."
}
if ($SshUser -notmatch '^[a-zA-Z_][a-zA-Z0-9_-]*$') {
    throw "SshUser contains unsupported characters."
}

Require-Command "ssh.exe"
Require-Command "scp.exe"
Require-Command "tar.exe"

$projectDir = Split-Path -Parent $PSScriptRoot
$archive = Join-Path ([System.IO.Path]::GetTempPath()) "taskitty-server-$([guid]::NewGuid().ToString('N')).tar.gz"
$target = "$SshUser@$ServerHost"
$remoteArchive = "/tmp/taskitty-server.tar.gz"

try {
    Write-Host "Packaging taskitty-server for $target..."
    Push-Location $projectDir
    try {
        # Package the service repository only. This keeps the desktop and Android
        # repositories out of a server deployment after the suite-folder move.
        & tar.exe --exclude=.env --exclude=target --exclude=.git -czf $archive .
        if ($LASTEXITCODE -ne 0) { throw "tar failed with exit code $LASTEXITCODE." }
    }
    finally { Pop-Location }

    if ($WhatIf) {
        Write-Host "WhatIf: would upload $archive to $target and deploy it at ~/taskitty-global-data-service."
        return
    }

    $sshArgs = @()
    if ($IdentityFile) {
        $resolvedKey = (Resolve-Path -LiteralPath $IdentityFile).Path
        $sshArgs += "-i", $resolvedKey
    }

    Write-Host "Uploading to $target..."
    & scp.exe @sshArgs $archive "${target}:$remoteArchive"
    if ($LASTEXITCODE -ne 0) { throw "scp failed with exit code $LASTEXITCODE." }

    # The .env file stays on the server and is never included in the archive.
    # Random hex values avoid URL-escaping problems in PostgreSQL's URL.
    $remoteScript = @'
set -eu
# Deploy under the connected user's home rather than /opt. This works for root
# and for a Docker-enabled deploy user without assuming /opt is writable.
deploy_dir="$HOME/taskitty-global-data-service"
archive=__ARCHIVE__
domain=__DOMAIN__
stage_dir=$(mktemp -d "$HOME/.taskitty-deploy.XXXXXX")
trap 'rm -rf "$stage_dir" "$archive"' EXIT

if ! command -v docker >/dev/null 2>&1 || ! docker compose version >/dev/null 2>&1; then
  echo "Docker Engine with the Compose plugin is required on this host." >&2
  exit 1
fi

tar -xzf "$archive" -C "$stage_dir"
if [ ! -f "$stage_dir/Cargo.toml" ] || [ ! -f "$stage_dir/compose.yaml" ]; then
  echo "deployment archive did not contain the Taskitty Server project root" >&2
  exit 1
fi
mkdir -p "$deploy_dir"
cp -a "$stage_dir/." "$deploy_dir/"
cd "$deploy_dir"

if [ ! -f .env ]; then
  db_password=$(openssl rand -hex 32)
  jwt_secret=$(openssl rand -hex 48)
  # The object store is a standalone deployment (scripts/deploy-minio.ps1,
  # ~/minio). Reuse its credentials when present so a fresh app .env works
  # against the real store; otherwise generate placeholders and warn.
  minio_access_key=""
  minio_secret_key=""
  if [ -f "$HOME/minio/.env" ]; then
    set -a; . "$HOME/minio/.env"; set +a
    minio_access_key="${MINIO_ROOT_USER:-}"
    minio_secret_key="${MINIO_ROOT_PASSWORD:-}"
  fi
  if [ -z "$minio_access_key" ] || [ -z "$minio_secret_key" ]; then
    minio_access_key=$(openssl rand -hex 10)
    minio_secret_key=$(openssl rand -hex 20)
    echo "WARNING: no standalone MinIO credentials found in $HOME/minio/.env." >&2
    echo "         Generated placeholder S3 keys; run scripts/deploy-minio.ps1 and" >&2
    echo "         set MINIO_ACCESS_KEY/MINIO_SECRET_KEY in .env to its values." >&2
  fi
  umask 077
  cat > .env <<EOF
POSTGRES_PASSWORD=$db_password
DATABASE_URL=postgres://global_data:$db_password@db:5432/global_data
JWT_SECRET=$jwt_secret
APP_DOMAIN=$domain
ALLOWED_ORIGINS=https://$domain
MINIO_ENDPOINT=http://taskitty-minio:9000
MINIO_PUBLIC_ENDPOINT=https://s3.$domain
MINIO_ACCESS_KEY=$minio_access_key
MINIO_SECRET_KEY=$minio_secret_key
RUST_LOG=global_data_service=info,tower_http=info
EOF
  echo "Created $deploy_dir/.env with fresh server-side secrets."
else
  echo "Keeping existing $deploy_dir/.env."
fi

if ! docker compose build app; then
  echo "ERROR: image build failed. Check free space and inodes on the server:" >&2
  df -h /tmp "$HOME" >&2 || true
  df -i /tmp "$HOME" >&2 || true
  docker system df >&2 || true
  echo "Inspect Docker build cache with 'docker builder du' before deciding whether to prune it." >&2
  exit 1
fi
docker compose up -d --remove-orphans
# Check service startup separately from the static web output. Compose assigns
# project-prefixed container names, so use the Compose service for both checks.
if [ -z "$(docker compose ps --status running -q app)" ]; then
  echo "ERROR: the app service did not stay running after startup." >&2
  docker compose logs --tail=100 app >&2 || true
  exit 1
fi
if ! docker compose exec -T app test -f /usr/local/share/global-data-service/web/index.html; then
  echo "ERROR: the running app container does not contain web/index.html." >&2
  docker compose logs --tail=100 app >&2 || true
  exit 1
fi
docker compose ps
echo "Deployment complete. Once public DNS for $domain points here, check: https://$domain/health"
'@
    $remoteScript = $remoteScript.Replace("__ARCHIVE__", $remoteArchive).Replace("__DOMAIN__", $Domain.ToLowerInvariant())
    # Bash treats CRLF within control lines as syntax, so force the transmitted
    # payload to Unix newlines even when this PowerShell file is edited on Windows.
    $remoteScript = $remoteScript.Replace("`r`n", "`n")
    $encodedScript = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($remoteScript))

    Write-Host "Deploying on $target..."
    & ssh.exe @sshArgs $target "printf '%s' '$encodedScript' | base64 -d | bash"
    if ($LASTEXITCODE -ne 0) { throw "Remote deployment failed with exit code $LASTEXITCODE." }
}
finally {
    Remove-Item -LiteralPath $archive -Force -ErrorAction SilentlyContinue
}
