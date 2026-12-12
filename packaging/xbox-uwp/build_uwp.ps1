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

if ($PackageAppx -and -not (Test-Path $CompilerDst)) {
    # FXC (the DX12 shader compiler wgpu uses on UWP) loads this DLL from the
    # package at runtime; a package without it compiles no shaders and the
    # game opens on a black screen. Fail the build instead of shipping that.
    throw "d3dcompiler_47.dll (x64) not found next to this script; copy it from 'Windows Kits\10\Redist\D3D\x64'."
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
    & $MsBuild (Join-Path $ScriptDir "HorizonUWP.sln") /t:Rebuild /p:Configuration=$Configuration /p:Platform=x64 /p:AppxBundle=Never /p:UapAppxPackageBuildMode=SideloadOnly
    if ($LASTEXITCODE -ne 0) {
        throw "MSBuild failed with exit code $LASTEXITCODE"
    }

    # 4. Sign the generated .msix with a local dev certificate (auto-created if missing).
    $PfxPath = Join-Path $ScriptDir "HorizonUWP_TestKey.pfx"
    $CerPath = Join-Path $ScriptDir "HorizonUWP_TestKey.cer"
    $CertPwd = "horizon"
    if (-not (Test-Path $PfxPath)) {
        $Cert = New-SelfSignedCertificate -Type Custom -Subject "CN=HorizonDev" -KeyUsage DigitalSignature -FriendlyName "HorizonUWP Dev Cert" -CertStoreLocation "Cert:\CurrentUser\My" -TextExtension @("2.5.29.37={text}1.3.6.1.5.5.7.3.3", "2.5.29.19={text}")
        $SecPwd = ConvertTo-SecureString -String $CertPwd -Force -AsPlainText
        Export-PfxCertificate -Cert $Cert -FilePath $PfxPath -Password $SecPwd | Out-Null
        Export-Certificate -Cert $Cert -FilePath $CerPath | Out-Null
    }
    $SignTool = Get-ChildItem "C:\Program Files (x86)\Windows Kits\10\bin\*\x64\signtool.exe" | Sort-Object FullName -Descending | Select-Object -First 1 -ExpandProperty FullName
    $Manifest = [xml](Get-Content -Raw (Join-Path $ScriptDir "Package.appxmanifest"))
    $Version = $Manifest.Package.Identity.Version
    $Msix = Get-ChildItem (Join-Path $ScriptDir "AppPackages") -Recurse -Filter "HorizonUWP_${Version}_x64.msix" | Sort-Object LastWriteTime -Descending | Select-Object -First 1
    if (-not $SignTool -or -not $Msix) {
        throw "Missing signtool or HorizonUWP x64 MSIX for version $Version."
    }

    # Check the actual payload, including builds made outside Visual Studio.
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $Archive = [System.IO.Compression.ZipFile]::OpenRead($Msix.FullName)
    try {
        foreach ($Name in @("AppxManifest.xml", "HorizonUWP.exe", "d3dcompiler_47.dll")) {
            $Entry = $Archive.GetEntry($Name)
            if (-not $Entry -or $Entry.Length -eq 0) {
                throw "Missing or empty MSIX entry: $Name"
            }
        }
        if (-not $Archive.GetEntry("Assets/horizon-26.3/horizon-resources.json")) {
            Write-Warning "No bundled resources. Upload the prepared tree to LocalState/horizon-26.3 with Device Portal before playing."
        }
    } finally {
        $Archive.Dispose()
    }

    & $SignTool sign /fd SHA256 /a /f $PfxPath /p $CertPwd $Msix.FullName
    if ($LASTEXITCODE -ne 0) {
        throw "signtool failed with exit code $LASTEXITCODE"
    }
    Write-Host "Signed MSIX ready: $($Msix.FullName)"
}
