[CmdletBinding()]
param([switch]$Source, [string]$Destination = (Join-Path $PSScriptRoot '../dist'))
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$manifest = Get-Content -LiteralPath (Join-Path $root 'Cargo.toml') -Raw
if ($manifest -notmatch '(?m)^version = "([0-9.]+)"') { throw 'Missing package version' }
$version = $Matches[1]
$kind = 'source'
if (!$Source) {
    if (!$IsWindows) { throw 'The desktop bundle requires Windows. Use -Source on other platforms.' }
    $kind = 'windows-' + [System.Runtime.InteropServices.RuntimeInformation]::ProcessArchitecture.ToString().ToLowerInvariant()
}
$dir = [IO.Directory]::CreateDirectory($ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Destination)).FullName
$base = Join-Path $dir "SoundCLI-$version-$kind"
foreach ($file in @($base, "$base.zip", "$base.zip.sha256")) {
    if (Test-Path -LiteralPath $file) { throw "Already exists $file" }
}
$files = @('README.md','LICENSE','THIRD-PARTY.txt','AGENTS.md','SECURITY.md','PRIVACY.md',
    'ARCHITECTURE.md','CHANGELOG.md','CONTRIBUTING.md','ROADMAP.md','experiments/README.md',
    'assets/recorder.png','assets/audition.png','assets/FiraSans-License.txt',
    'examples/beat.json','examples/song.json','examples/podcast.json')
$trees = @{docs='*.md'}
if ($Source) {
    $files += @('Cargo.toml','Cargo.lock','build.rs','rustfmt.toml','.gitignore',
        'assets/FiraSans-Bold.ttf','assets/FiraSans-Regular.ttf','scripts/package.ps1',
        '.github/ISSUE_TEMPLATE/bug_report.yml','.github/ISSUE_TEMPLATE/feature_request.yml',
        '.github/pull_request_template.md','.github/workflows/test.yml','.github/workflows/release.yml')
    $trees['src'] = '*.rs'
    $trees['tests'] = '*.rs'
} else {
    $files += @('target/release/soundcli.exe','target/release/soundcli-recorder.exe')
}
foreach ($tree in $trees.Keys) {
    foreach ($item in Get-ChildItem -LiteralPath (Join-Path $root $tree) -File -Recurse -Filter $trees[$tree]) {
        $files += [IO.Path]::GetRelativePath($root, $item.FullName)
    }
}
foreach ($name in $files) {
    $path = Join-Path $root $name
    $entry = Get-Item -Force -LiteralPath $path
    while ($entry.FullName -ne $root) {
        if ($entry.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Linked path $name" }
        $entry = Get-Item -Force -LiteralPath (Split-Path -Parent $entry.FullName)
    }
    $out = Join-Path $base ($name -replace '^target/release/', '')
    [void][IO.Directory]::CreateDirectory((Split-Path -Parent $out))
    [IO.File]::Copy($path, $out)
}
[IO.Compression.ZipFile]::CreateFromDirectory($base, "$base.zip")
$hash = (Get-FileHash -LiteralPath "$base.zip" -Algorithm SHA256).Hash.ToLowerInvariant()
"$hash  $([IO.Path]::GetFileName($base)).zip" | Set-Content -LiteralPath "$base.zip.sha256" -Encoding ascii
Write-Output "$base.zip"
