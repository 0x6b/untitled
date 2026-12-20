param(
    [Parameter(Mandatory)] [string] $BuildMessages,
    [Parameter(Mandatory)] [string] $SourceRepository,
    [Parameter(Mandatory)] [ValidatePattern('^[a-f0-9]{40}$')] [string] $SourceCommit
)

$ErrorActionPreference = 'Stop'
$messages = Get-Content -LiteralPath $BuildMessages | ForEach-Object { $_ | ConvertFrom-Json }
$executables = @($messages | Where-Object {
    $_.reason -eq 'compiler-artifact' -and $_.target.name -eq 'untitled' -and $_.executable
} | Select-Object -ExpandProperty executable -Unique)
$outputs = @($messages | Where-Object {
    $_.reason -eq 'build-script-executed' -and $_.package_id -match '#textlint-v8@0\.5\.2$'
} | Select-Object -ExpandProperty out_dir -Unique)
if ($executables.Count -ne 1 -or $outputs.Count -ne 1) {
    throw 'Expected one untitled executable and one textlint-v8 0.5.2 build output'
}
$notice = Join-Path $outputs[0] 'THIRD_PARTY_NOTICES.txt'
foreach ($marker in @('V8 prebuilt target: aarch64-pc-windows-msvc', 'EMBEDDED NPM PACKAGES', 'KUROMOJIN ANALYZER AND DICTIONARY', 'Nara Institute of Science', 'NO WARRANTY')) {
    if (-not (Select-String -LiteralPath $notice -SimpleMatch $marker -Quiet)) {
        throw "Missing textlint-v8 notice section: $marker"
    }
}

$stage = New-Item -ItemType Directory -Path (Join-Path ([IO.Path]::GetTempPath()) ([guid]::NewGuid()))
try {
    Copy-Item -LiteralPath $executables[0] -Destination (Join-Path $stage 'untitled.exe')
    foreach ($path in @(
        'LICENSE', 'LICENSE-MPL-2.0',
        'assets/fonts/LICENSE-Warpnine', 'assets/fonts/LICENSE-Emoji',
        'assets/preview/LICENSE-gh-mdp', 'assets/preview/LICENSE-github-markdown-css', 'assets/preview/LICENSE-octicons',
        'crates/untitled-assistant/src/defaults/yomiyasu/LICENSE',
        'crates/untitled-ime/assets/NOTICE', 'crates/untitled-ime/assets/LICENSE-AzooKey', 'crates/untitled-ime/assets/LICENSE-Mozc',
        'vendor/simdutf/LICENSE', 'vendor/simdutf/cpp/LICENSE-MIT', 'vendor/simdutf/cpp/LICENSE-APACHE',
        'docs/licenses/windows-arm64'
    )) {
        $destination = Join-Path $stage $path
        New-Item -ItemType Directory -Force -Path (Split-Path -Parent $destination) | Out-Null
        Copy-Item -LiteralPath $path -Destination $destination -Recurse
    }
    Copy-Item -LiteralPath $notice -Destination (Join-Path $stage 'docs/licenses/windows-arm64/THIRD_PARTY_NOTICES.txt')

    # Keep the license files from the exact packages Cargo compiled, including cached ones.
    $rust = New-Item -ItemType Directory -Path (Join-Path $stage 'docs/licenses/rust')
    $packages = $messages | Where-Object { $_.reason -eq 'compiler-artifact' } |
        Sort-Object -Property package_id -Unique
    $packages | ForEach-Object {
        $source = Split-Path -Parent $_.manifest_path
        $files = @(Get-ChildItem -LiteralPath $source -File | Where-Object { $_.Name -match '^(licen[cs]e|copying|notice|copyright)' })
        if ($_.target.name -eq 'rune') {
            $root = Split-Path -Parent (Split-Path -Parent $source)
            $files += Get-Item -LiteralPath (Join-Path $root 'LICENSE'), (Join-Path $root 'THIRD_PARTY_NOTICES.md')
            $files += Get-ChildItem -LiteralPath (Join-Path $source 'assets') -Filter '*-LICENSE.txt'
        }
        if ($files.Count -eq 0) {
            "$($_.package_id) (no top-level notice in Cargo source)"
        } else {
            $directory = New-Item -ItemType Directory -Path (Join-Path $rust (Split-Path -Leaf $source))
            $files | Copy-Item -Destination $directory.FullName
            "$($_.package_id) ($($directory.Name)/)"
        }
    } | Set-Content -LiteralPath (Join-Path $rust 'INDEX.txt')

    @"
Untitled for Windows ARM64

Before running untitled.exe, install the Microsoft Visual C++ v14 Redistributable
for ARM64 if it is not already installed: https://aka.ms/vc14/vc_redist.arm64.exe
The ZIP does not include the installer or its DLLs.

License: GPL-3.0-or-later (see LICENSE).
Third-party notices: docs/licenses/, assets/, crates/untitled-ime/assets/, and vendor/simdutf/.

The application source for this exact build is available at no extra charge:
$SourceRepository/archive/$SourceCommit.zip

Build recipe: .github/workflows/windows.yml at the same commit.
For additional dependency sources and build inputs, see docs/licenses/windows-arm64/textlint-v8-sources.md in this ZIP.
"@ | Set-Content -LiteralPath (Join-Path $stage 'SOURCE.txt')

    New-Item -ItemType Directory -Force -Path 'target/dist' | Out-Null
    $zip = 'target/dist/untitled-windows-arm64.zip'
    Compress-Archive -Path (Join-Path $stage '*') -DestinationPath $zip -Force
    $archive = [IO.Compression.ZipFile]::OpenRead((Resolve-Path $zip).Path)
    try {
        $files = @(Get-ChildItem -LiteralPath $stage.FullName -Recurse -File)
        if (@($archive.Entries | Where-Object Name).Count -ne $files.Count) {
            throw 'Unexpected file count in Windows ZIP'
        }
        foreach ($file in $files) {
            $name = [IO.Path]::GetRelativePath($stage.FullName, $file.FullName).Replace('\', '/')
            $entry = $archive.GetEntry($name)
            if (-not $entry) { throw "Missing ZIP entry: $name" }
            $stream = $entry.Open()
            try {
                if ((Get-FileHash -InputStream $stream).Hash -ne (Get-FileHash -LiteralPath $file.FullName).Hash) {
                    throw "ZIP entry differs from staged file: $name"
                }
            } finally {
                $stream.Dispose()
            }
        }
        Write-Host "Verified $($files.Count) ZIP files against the staged executable, notices and source instructions."
    } finally {
        $archive.Dispose()
    }
} finally {
    Remove-Item -LiteralPath $stage -Recurse -Force
}
