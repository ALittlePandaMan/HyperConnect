#Requires -Version 7.0
param([Parameter(Mandatory)][string]$Version)
$ErrorActionPreference = 'Stop'
if ($Version -cnotmatch '\A(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\z') {
    throw 'Enter the stable version as MAJOR.MINOR.PATCH without a prefix.'
}
Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    $meta = cargo metadata --locked --format-version 1 --no-deps | ConvertFrom-Json
    if ($LASTEXITCODE) { throw 'Could not read Cargo metadata.' }
    $client = @($meta.packages | Where-Object name -eq 'hc-app')
    if ($client.Count -ne 1 -or $client[0].version -cne $Version) {
        throw 'Version does not match hc-app. Update the workspace manifest and lockfile first.'
    }
    Write-Output "HyperConnect v$Version"
} finally {
    Pop-Location
}
