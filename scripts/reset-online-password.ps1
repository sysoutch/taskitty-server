[CmdletBinding()]
param(
    [string]$ServerHost = "95.179.186.236",
    [Parameter(Mandatory)]
    [string]$SshUser,
    [Parameter(Mandatory)]
    [string]$Email,
    [string]$IdentityFile
)

$ErrorActionPreference = "Stop"
if ($SshUser -notmatch '^[a-zA-Z_][a-zA-Z0-9_-]*$') { throw "SshUser contains unsupported characters." }
if ($Email.Trim() -notmatch '^[^\s@]+@[^\s@]+\.[^\s@]+$' -or $Email.Length -gt 320) { throw "Email must be a valid account email address." }
if (-not (Get-Command ssh.exe -ErrorAction SilentlyContinue)) { throw "OpenSSH (ssh.exe) is required." }

$first = Read-Host "New password (minimum 12 characters)" -AsSecureString
$second = Read-Host "Repeat new password" -AsSecureString
$firstHandle = [Runtime.InteropServices.Marshal]::SecureStringToBSTR($first)
$secondHandle = [Runtime.InteropServices.Marshal]::SecureStringToBSTR($second)
try {
    $password = [Runtime.InteropServices.Marshal]::PtrToStringBSTR($firstHandle)
    $confirmation = [Runtime.InteropServices.Marshal]::PtrToStringBSTR($secondHandle)
    if ($password -cne $confirmation) { throw "Passwords do not match." }
    if ($password.Length -lt 12) { throw "Password must be at least 12 characters." }

    $sshArgs = @()
    if ($IdentityFile) { $sshArgs += "-i", (Resolve-Path -LiteralPath $IdentityFile).Path }
    $target = "$SshUser@$ServerHost"
    # The password travels only through SSH standard input, never as a command
    # argument, environment variable, deployment artifact, or terminal echo.
    $remote = "cd `$HOME/taskitty-global-data-service && docker compose exec -T app /usr/local/bin/global-data-service reset-password '$($Email.Trim())'"
    $password | & ssh.exe @sshArgs $target $remote
    if ($LASTEXITCODE -ne 0) { throw "Remote password reset failed with exit code $LASTEXITCODE." }
    Write-Host "Password reset completed. Sign in again to issue a fresh 12-hour token."
}
finally {
    [Runtime.InteropServices.Marshal]::ZeroFreeBSTR($firstHandle)
    [Runtime.InteropServices.Marshal]::ZeroFreeBSTR($secondHandle)
    $password = $null
    $confirmation = $null
}
