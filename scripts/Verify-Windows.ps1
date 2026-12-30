#Requires -Version 7.0
$ErrorActionPreference = 'Stop'
Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    $env:CARGO_TARGET_DIR = Join-Path $PWD.Path 'target'
    cargo fetch --locked --target x86_64-pc-windows-msvc
    if ($LASTEXITCODE) { throw 'Failed to fetch locked dependencies.' }
    & ./crates/hc-audio-receiver/scripts/Check-MIT.ps1
    cargo test --locked --offline --workspace --release
    if ($LASTEXITCODE) { throw 'Workspace tests failed.' }
    foreach ($lib in 'mi-lan', 'mi-proto') {
        cargo test --locked --manifest-path "vendor/$lib/Cargo.toml" --release --lib
        if ($LASTEXITCODE) { throw "Tests failed for $lib." }
    }
    cargo build --locked --offline --release -p hc-app
    if ($LASTEXITCODE) { throw 'Client build failed.' }
} finally {
    Pop-Location
}
