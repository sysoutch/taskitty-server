[CmdletBinding()]
param(
    [string]$ServiceUrl = "https://taskitty.urage.net",
    [Parameter(Mandatory)]
    [string]$WorkspaceId,
    [string]$BearerToken
)

$baseUrl = $ServiceUrl.TrimEnd('/')
if ($baseUrl -notmatch '^https://') {
    throw "ServiceUrl must use HTTPS."
}

$workspace = [guid]::Empty
if (-not [guid]::TryParse($WorkspaceId, [ref]$workspace)) {
    throw "WorkspaceId must be a UUID."
}

if ([string]::IsNullOrWhiteSpace($BearerToken)) {
    $secureToken = Read-Host "Bearer token" -AsSecureString
    $tokenHandle = [Runtime.InteropServices.Marshal]::SecureStringToBSTR($secureToken)
    try {
        $BearerToken = [Runtime.InteropServices.Marshal]::PtrToStringBSTR($tokenHandle)
    }
    finally {
        [Runtime.InteropServices.Marshal]::ZeroFreeBSTR($tokenHandle)
    }
}

if ([string]::IsNullOrWhiteSpace($BearerToken)) {
    throw "A bearer token is required."
}

Write-Warning "This permanently removes online workspace $workspace, its membership records, and its server snapshot. Local SQLite files are not changed."
if ((Read-Host "Type DELETE to continue") -cne "DELETE") {
    Write-Host "Cancelled."
    return
}

try {
    Invoke-RestMethod -Method Delete -Uri "$baseUrl/v1/workspaces/$workspace" -Headers @{ Authorization = "Bearer $BearerToken" } | Out-Null
    Write-Host "Online workspace deleted."
}
finally {
    $BearerToken = $null
}
