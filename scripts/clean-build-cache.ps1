[CmdletBinding()]
param(
    [string]$ServerHost = "95.179.186.236",
    [string]$SshUser,
    [string]$IdentityFile
)

$ErrorActionPreference = "Stop"
if ([string]::IsNullOrWhiteSpace($SshUser)) {
    $SshUser = Read-Host "SSH user [root]"
    if ([string]::IsNullOrWhiteSpace($SshUser)) { $SshUser = "root" }
}
if ($SshUser -notmatch '^[a-zA-Z_][a-zA-Z0-9_-]*$') {
    throw "SshUser contains unsupported characters."
}
if ($ServerHost -notmatch '^[a-zA-Z0-9][a-zA-Z0-9.-]*$') {
    throw "ServerHost must be a hostname or IPv4 address."
}

$sshArgs = @('-t')
if ($IdentityFile) {
    $sshArgs += '-i', (Resolve-Path -LiteralPath $IdentityFile).Path
}
$target = "$SshUser@$ServerHost"
Write-Host "Inspecting Docker usage and pruning build cache unused for seven days on $target."
Write-Host "Docker will ask for confirmation. This affects build cache for all projects on the host."
& ssh.exe @sshArgs $target "docker system df && docker builder prune --filter 'until=168h' && df -h /"
if ($LASTEXITCODE -ne 0) { throw "Remote cache cleanup failed with exit code $LASTEXITCODE." }
