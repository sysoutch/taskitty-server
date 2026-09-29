[CmdletBinding()]
param([string]$ServerHost = "95.179.186.236", [string]$SshUser, [string]$IdentityFile)
$ErrorActionPreference = "Stop"
if (!$SshUser) { $SshUser = Read-Host "SSH user [root]"; if (!$SshUser) { $SshUser = "root" } }
$ssh = @("-tt"); if ($IdentityFile) { $ssh += "-i", (Resolve-Path -LiteralPath $IdentityFile).Path }
$remote = @'
set -eu
if [ "$(id -u)" = 0 ]; then SUDO=""; else SUDO=sudo; fi
. /etc/os-release
[ "${ID:-}" = debian ] || { echo "Debian required" >&2; exit 1; }
$SUDO apt-get update
$SUDO apt-get install -y ca-certificates curl
$SUDO install -m 0755 -d /etc/apt/keyrings
curl -fsSL https://download.docker.com/linux/debian/gpg | $SUDO gpg --dearmor -o /etc/apt/keyrings/docker.gpg
$SUDO chmod a+r /etc/apt/keyrings/docker.gpg
echo "deb [arch=$(dpkg --print-architecture) signed-by=/etc/apt/keyrings/docker.gpg] https://download.docker.com/linux/debian $VERSION_CODENAME stable" | $SUDO tee /etc/apt/sources.list.d/docker.list >/dev/null
$SUDO apt-get update
$SUDO apt-get install -y docker-ce docker-ce-cli containerd.io docker-buildx-plugin docker-compose-plugin
$SUDO systemctl enable --now docker
if [ "$(id -u)" != 0 ]; then $SUDO usermod -aG docker "$USER"; echo "Reconnect after this command so docker group access takes effect."; fi
$SUDO docker info >/dev/null
echo "Docker Engine and Compose are ready."
'@
$encoded = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($remote))
& ssh.exe @ssh "$SshUser@$ServerHost" "printf '%s' '$encoded' | base64 -d | bash"
if ($LASTEXITCODE -ne 0) { throw "Docker provisioning failed with exit code $LASTEXITCODE." }
