#requires -Version 7.0
# No network unless requested. Never install modules in a user's file manager.
[CmdletBinding()]
param([switch]$Download, [switch]$Build)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$docs = Join-Path $root 'docs/totalcmd-plugins'
$samples = Join-Path $root 'inspiration/totalcmd-plugins'
$out = Join-Path $root 'target/tc-plugins'
$seven = Join-Path $env:ProgramFiles '7-Zip/7z.exe'
if (!(Test-Path -LiteralPath $seven)) { throw "7-Zip required: $seven" }
$null = New-Item -ItemType Directory -Force -Path $docs,$samples,$out
foreach ($line in Get-Content -LiteralPath "$docs/packages.txt") {
    $hash, $url = $line.Split(' ')
    $name = [IO.Path]::GetFileNameWithoutExtension($url)
    $book = $name.EndsWith('_chm')
    $dir = if ($book) { $docs } else { $samples }
    $zip = Join-Path $dir "$name.zip"
    if ($Download -and !(Test-Path -LiteralPath $zip)) {
        Invoke-WebRequest -Uri $url -OutFile $zip
    }
    if ((Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash -ne $hash) {
        throw "Unexpected archive: $zip"
    }
    $destination = if ($book) { $docs } else { Join-Path $samples $name }
    Expand-Archive -LiteralPath $zip -DestinationPath $destination -Force
}
foreach ($book in 'fsplugin','listplugin','contentplugin','pkplugin') {
    & $seven x -y "-o$docs/$book" "$docs/$book.chm" | Out-Null
    if ($LASTEXITCODE) { throw "Cannot unpack $book" }
}
if (!$Build) { return }

if ($env:VSCMD_ARG_TGT_ARCH -ne 'x64') {
    $vswhere = Join-Path ([Environment]::GetFolderPath('ProgramFilesX86')) 'Microsoft Visual Studio/Installer/vswhere.exe'
    $vs = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
    if (!$vs) { throw 'MSVC x64 required' }
    & "$vs/Common7/Tools/Launch-VsDevShell.ps1" -Arch amd64 -HostArch amd64 -SkipAutomaticLocation
}
Copy-Item -LiteralPath "$samples/diskdir/diskdir.wcx64","$samples/wdx_filesys/filesys.wdx64" -Destination $out
foreach ($sample in 'sampleplugin','listplugsample') {
    $work = Join-Path $out $sample
    Expand-Archive -LiteralPath "$samples/$sample.zip" -DestinationPath $work -Force
    Push-Location $work
    try {
        $extra = @()
        if ($sample -eq 'sampleplugin') {
            $base = 'fsplugin'
            $ext = 'wfx64'
            (Get-Content fsplugin.rc -Raw).Replace('afxres.h','winres.h') | Set-Content fsplugin.rc -Encoding ascii
            & rc.exe /nologo fsplugin.rc
            if ($LASTEXITCODE) { throw 'Resource compilation failed' }
            $extra = @('fsplugin.res')
        } else {
            $base = 'listplug'
            $ext = 'wlx64'
        }
        # Preserve the archives. Rename the modified WFX as required by its ReadMe.
        $cpp = (Get-Content "$base.cpp" -Raw -Encoding Latin1).Replace('abs(GetCurrentTime()-lastloadtime)', '(GetCurrentTime()-lastloadtime)')
        $cpp.Replace('(int)Hdl','(INT_PTR)Hdl').Replace('(int)FLibHandle','(UINT_PTR)FLibHandle').Replace('"Drives"','"MC Test Drives"') |
            Set-Content "$base.cpp" -Encoding Latin1
        & cl.exe /nologo /LD /O2 /EHsc /D_CRT_SECURE_NO_WARNINGS /D_CRT_NONSTDC_NO_WARNINGS "$base.cpp" cunicode.cpp @extra /link "/def:$base.def" "/out:$out/$base.$ext" user32.lib shell32.lib gdi32.lib comdlg32.lib advapi32.lib
        if ($LASTEXITCODE) { throw "Cannot build $base" }
    } finally { Pop-Location }
}
