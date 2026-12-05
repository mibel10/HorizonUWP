param(
    [string]$SourceDir = "",
    [ValidateSet("Bundle", "PrintPortalSteps")]
    [string]$Mode = "Bundle"
)

$ErrorActionPreference = "Stop"
$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$RepoRoot = Resolve-Path (Join-Path $ScriptDir "..\..")

if ([string]::IsNullOrWhiteSpace($SourceDir)) {
    $SourceDir = Join-Path $RepoRoot ".local\horizon-client\26.3"
}

if (-not (Test-Path $SourceDir)) {
    Write-Warning "Prepared 26.3 resources not found at: $SourceDir"
    Write-Host "Run horizon-prepare on your PC first (with your Minecraft Java 26.3 install):"
    Write-Host "  cargo run -p horizon-prepare"
    exit 1
}

if ($Mode -eq "Bundle") {
    $DstDir = Join-Path $ScriptDir "Assets\horizon-26.3"
    Write-Host "Copying prepared 26.3 resources to $DstDir ..."
    New-Item -ItemType Directory -Force -Path $DstDir | Out-Null
    robocopy $SourceDir $DstDir /E /NFL /NDL /NJH /NJS /NC /NS | Out-Null
    if ($LASTEXITCODE -ge 8) {
        throw "robocopy failed with exit code $LASTEXITCODE"
    }
    Write-Host "Done! Resources will be bundled into the .msix/.appx package."
} else {
    Write-Host "=== Xbox Device Portal Upload Steps ==="
    Write-Host "1. Open https://<XBOX-IP>:11443 in your browser."
    Write-Host "2. Go to File Explorer -> LocalAppData -> HorizonUWP -> LocalState."
    Write-Host "3. Create a folder named 'horizon-26.3' and upload the contents of:"
    Write-Host "   $SourceDir"
}
