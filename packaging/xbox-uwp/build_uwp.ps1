param(
    [ValidateSet("Debug", "Release")]
    [string]$Configuration = "Release",
    [switch]$SkipRust,
    [switch]$PackageAppx
)

$ErrorActionPreference = "Stop"
$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$RepoRoot = Resolve-Path (Join-Path $ScriptDir "..\..")

# 1. Ensure d3dcompiler_47.dll (x64) is present for wgpu DX12 FXC shader compilation.
$CompilerDst = Join-Path $ScriptDir "d3dcompiler_47.dll"
if (-not (Test-Path $CompilerDst)) {
    $CompilerSrc = Get-ChildItem "C:\Program Files (x86)\Windows Kits\10\Redist\D3D\x64\d3dcompiler_47.dll" -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($CompilerSrc) {
        Copy-Item $CompilerSrc.FullName $CompilerDst -Force
        Write-Host "Copied d3dcompiler_47.dll from $($CompilerSrc.FullName)"
    } else {
        Write-Warning "d3dcompiler_47.dll not found in Windows Kits 10 Redist\D3D\x64."
    }
}

# 2. Build horizon_uwp.lib for x86_64-uwp-windows-msvc.
if (-not $SkipRust) {
    $env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"
    Push-Location $RepoRoot
    try {
        $CargoArgs = @("+nightly", "build", "-Z", "build-std=std,panic_abort", "--target", "x86_64-uwp-windows-msvc", "-p", "horizon-uwp")
        if ($Configuration -eq "Release") {
            $CargoArgs += "--release"
        }
        Write-Host "Running: cargo $($CargoArgs -join ' ')"
        & cargo @CargoArgs
        if ($LASTEXITCODE -ne 0) {
            throw "cargo build failed with exit code $LASTEXITCODE"
        }
    } finally {
        Pop-Location
    }
}

# 3. Optional MSBuild packaging into .msix/.appx.
if ($PackageAppx) {
    $VsWhere = "C:\Program Files (x86)\Microsoft Visual Studio\Installer\vswhere.exe"
    $MsBuild = $null
    if (Test-Path $VsWhere) {
        $MsBuild = & $VsWhere -latest -requires Microsoft.Component.MSBuild -find "MSBuild\**\Bin\amd64\MSBuild.exe" | Select-Object -First 1
    }
    if (-not $MsBuild) {
        throw "MSBuild.exe not found via vswhere."
    }
    & $MsBuild (Join-Path $ScriptDir "HorizonUWP.sln") /p:Configuration=$Configuration /p:Platform=x64 /p:AppxBundle=Never /p:UapAppxPackageBuildMode=SideloadOnly
    if ($LASTEXITCODE -ne 0) {
        throw "MSBuild failed with exit code $LASTEXITCODE"
    }
}
