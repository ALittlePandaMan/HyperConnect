#Requires -Version 7.0
[CmdletBinding()]
param([switch]$UpdateNotices)
$ErrorActionPreference = 'Stop'
$crate = Split-Path -Parent $PSScriptRoot
Push-Location -LiteralPath $crate
try {
    # Restrict the review to the actual receiver build graph. Cargo metadata
    # alone would include all unrelated members of the desktop workspace.
    $target = 'x86_64-pc-windows-msvc'
    $packages = cargo tree -p hc-audio-receiver --locked --offline --target $target --prefix none --format '{p}' --edges normal,build --no-dedupe | Sort-Object -Unique
    if ($LASTEXITCODE -ne 0 -or !$packages) { throw 'Cannot read receiver graph.' }
    $ids = @{}
    foreach ($line in $packages) {
        if ($line -notmatch '^(\S+) v(\S+)') { throw "Unknown dependency $line" }
        $ids["$($Matches[1]) $($Matches[2])"] = $true
    }
    $metadata = cargo metadata --locked --offline --format-version 1 --filter-platform $target | ConvertFrom-Json
    if ($LASTEXITCODE -ne 0 -or !$metadata.packages.Count) {
        throw 'Cannot enumerate locked packages. Fetch them before checking.'
    }
    $localPackages = @{
        'hc-audio-receiver' = 'Cargo.toml'
        'mi-channel' = 'vendor/mi-channel/Cargo.toml'
    }
    $groups = [ordered]@{}
    $review = @($metadata.packages | Where-Object { $ids.ContainsKey("$($_.name) $($_.version)") } | Sort-Object name,version)
    if ($review.Count -ne $ids.Count) { throw "Could not uniquely match all packages" }
    foreach ($p in $review) {
        if ($p.license -cnotin @('MIT','Unlicense OR MIT','MIT OR Apache-2.0','Apache-2.0 OR MIT','MIT/Apache-2.0')) {
            throw "Review license of $($p.name) $($p.version) [$($p.license)]"
        }
        if ($localPackages.ContainsKey($p.name)) {
            $expected = (Resolve-Path -LiteralPath $localPackages[$p.name]).Path
            if ($p.source -or $p.manifest_path -ne $expected) {
                throw "Unexpected source of $($p.name)"
            }
            if ($p.name -ne 'mi-channel') { continue }
        } elseif ($p.source -ne 'registry+https://github.com/rust-lang/crates.io-index') {
            throw "Unreviewed source for $($p.name)"
        }
        $dir = Split-Path -Parent $p.manifest_path
        $notice = Get-ChildItem -LiteralPath $dir -File | Where-Object {
            $_.Name -eq 'LICENSE-MIT' -or ($p.license -eq 'MIT' -and $_.Name -eq 'LICENSE')
        } | Select-Object -First 1
        if (!$notice) { throw "No MIT notice for $($p.name)" }
        $body = [IO.File]::ReadAllText($notice.FullName).Replace([string][char]13,'').TrimEnd()
        if ($body -notmatch 'Permission is hereby granted') { throw "Review $($p.name) notice" }
        if (!$groups.Contains($body)) { $groups[$body] = @() }
        $groups[$body] += "$($p.name) $($p.version)"
    }
    $lines = @('# Third-party MIT notices', '',
        'This list covers the Windows x64 normal and build dependencies of hc-audio-receiver in the workspace lockfile. The MIT option is selected for dual-licensed crates.', '')
    foreach ($entry in $groups.GetEnumerator()) {
        $lines += @("## $($entry.Value -join ', ')", '', '~~~text', $entry.Key, '~~~', '')
    }
    $output = $lines -join [char]10
    $path = Join-Path $crate 'THIRD_PARTY_NOTICES.md'
    if ($UpdateNotices) {
        [IO.File]::WriteAllText($path, $output, [Text.UTF8Encoding]::new($false))
    } elseif (!(Test-Path -LiteralPath $path) -or [IO.File]::ReadAllText($path).Replace([string][char]13,'') -cne $output) {
        throw 'Review license changes and rerun with -UpdateNotices.'
    }
    "Checked $($review.Count) packages including local crates. MIT notices match."
} finally {
    Pop-Location
}
