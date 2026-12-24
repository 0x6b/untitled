param(
    [Parameter(Mandatory)] [string] $BuildMessages,
    [Parameter(Mandatory)] [string] $SourceRepository,
    [Parameter(Mandatory)] [ValidatePattern('^[a-f0-9]{40}$')] [string] $SourceCommit,
    [string] $OutputDirectory = 'target/dist'
)

$ErrorActionPreference = 'Stop'
$messages = Get-Content -LiteralPath $BuildMessages | ForEach-Object { $_ | ConvertFrom-Json }
$executables = @($messages | Where-Object {
    $_.reason -eq 'compiler-artifact' -and $_.target.name -eq 'untitled' -and $_.executable
} | Select-Object -ExpandProperty executable -Unique)
$outputs = @($messages | Where-Object {
    $_.reason -eq 'build-script-executed' -and $_.package_id -match '#textlint-v8@0\.6\.0$'
} | Select-Object -ExpandProperty out_dir -Unique)
if ($executables.Count -ne 1 -or $outputs.Count -ne 1) {
    throw 'Expected one untitled executable and one textlint-v8 0.6.0 build output'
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
    $licenses = New-Item -ItemType Directory -Path (Join-Path $stage 'licenses')
    $notices = @{
        'LICENSE' = 'LICENSE'
        'LICENSE-MPL-2.0' = 'LICENSE-MPL-2.0'
        'LICENSE-Warpnine' = 'assets/fonts/LICENSE-Warpnine'
        'LICENSE-JetBrainsMono' = 'assets/fonts/LICENSE-JetBrainsMono'
        'LICENSE-Emoji' = 'assets/fonts/LICENSE-Emoji'
        'LICENSE-gh-mdp' = 'assets/preview/LICENSE-gh-mdp'
        'LICENSE-github-markdown-css' = 'assets/preview/LICENSE-github-markdown-css'
        'LICENSE-octicons' = 'assets/preview/LICENSE-octicons'
        'NOTICE-Zed' = 'assets/icons/NOTICE-Zed'
        'LICENSE-Zed' = 'assets/icons/LICENSE-Zed'
        'LICENSE-Lucide' = 'assets/icons/LICENSE-Lucide'
        'LICENSE-Phosphor' = 'assets/icons/LICENSE-Phosphor'
        'LICENSE-yomiyasu' = 'crates/untitled-assistant/src/defaults/yomiyasu/LICENSE'
        'NOTICE-Shizuku' = 'crates/untitled-ime/assets/NOTICE'
        'LICENSE-AzooKey' = 'crates/untitled-ime/assets/LICENSE-AzooKey'
        'LICENSE-Mozc' = 'crates/untitled-ime/assets/LICENSE-Mozc'
        'LICENSE-simdutf' = 'vendor/simdutf/LICENSE'
        'LICENSE-simdutf-cpp-MIT' = 'vendor/simdutf/cpp/LICENSE-MIT'
        'LICENSE-simdutf-cpp-APACHE' = 'vendor/simdutf/cpp/LICENSE-APACHE'
        'README.md' = 'docs/licenses/README.md'
        'textlint-v8-sources.md' = 'docs/licenses/textlint-v8-sources.md'
        'THIRD_PARTY_NOTICES.txt' = $notice
    }
    foreach ($name in $notices.Keys) {
        Copy-Item -LiteralPath $notices[$name] -Destination (Join-Path $licenses $name)
    }
    Copy-Item -Recurse -LiteralPath 'crates/untitled-backup/web/licenses' -Destination (Join-Path $licenses 'FileKey')

    # Keep the license files from the exact packages Cargo compiled, including cached ones.
    $names = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    $names.UnionWith([string[]]$notices.Keys)
    $packages = $messages | Where-Object { $_.reason -eq 'compiler-artifact' } |
        Sort-Object -Property package_id -CaseSensitive -Unique
    $inventory = $packages | ForEach-Object {
        $source = Split-Path -Parent $_.manifest_path
        $files = @(Get-ChildItem -LiteralPath $source | Where-Object { $_.Name -match '^(licen[cs]e|copying|notice|copyright)' } |
            ForEach-Object { Get-ChildItem -LiteralPath $_.FullName -File -Recurse })
        if ($_.target.name -eq 'rune') {
            $root = Split-Path -Parent (Split-Path -Parent $source)
            $files += Get-Item -LiteralPath (Join-Path $root 'LICENSE'), (Join-Path $root 'THIRD_PARTY_NOTICES.md')
            $files += Get-ChildItem -LiteralPath (Join-Path $source 'assets') -Filter '*-LICENSE.txt'
        }
        if ($files.Count -eq 0) {
            "$($_.package_id) (no top-level notice in Cargo source)"
        } else {
            $_.package_id
            $prefix = Split-Path -Leaf $source
            foreach ($file in ($files | Sort-Object FullName -CaseSensitive)) {
                $original = [IO.Path]::GetRelativePath($source, $file.FullName).Replace('\', '/')
                $name = "$prefix-$($file.Name)"
                for ($i = 2; -not $names.Add($name); $i++) {
                    $name = "$prefix-$i-$($file.Name)"
                }
                Copy-Item -LiteralPath $file.FullName -Destination (Join-Path $licenses $name)
                "  $original -> $name"
            }
        }
    }
    Add-Content -LiteralPath (Join-Path $licenses 'README.md') -Value @(
        ''
        '```text'
        $inventory
        '```'
    )

    $recipe = if ($IsLinux) { 'scripts/bundle-windows.sh' } else { '.github/workflows/windows.yml' }
    @"
Untitled for Windows ARM64

Before running untitled.exe, install the Microsoft Visual C++ v14 Redistributable
for ARM64 if it is not already installed: https://aka.ms/vc14/vc_redist.arm64.exe
The ZIP does not include the installer or its DLLs.

License: GPL-3.0-or-later (see licenses/LICENSE).
Keep licenses/ with untitled.exe. See licenses/README.md for third-party notices,
including the dictionary disclaimer in licenses/THIRD_PARTY_NOTICES.txt.

The application source for this exact build is available at no extra charge:
$SourceRepository/archive/$SourceCommit.zip

Build recipe: $recipe at the same commit.
For additional dependency sources and build inputs, see licenses/textlint-v8-sources.md in this ZIP.
"@ | Set-Content -LiteralPath (Join-Path $stage 'SOURCE.txt')

    New-Item -ItemType Directory -Force -Path $OutputDirectory | Out-Null
    $zip = Join-Path $OutputDirectory 'untitled-windows-arm64.zip'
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
