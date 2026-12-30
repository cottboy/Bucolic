#Requires -Version 7.2
[CmdletBinding()]
param(
    [switch]$Installer,
    [string]$Python = 'python',
    [string]$Upx = 'upx',
    [string]$SevenZip = '7z',
    [string]$Wix,
    [string]$WixUI,
    [ValidateRange(1, 32)][int]$Jobs = 6
)

$ErrorActionPreference = 'Stop'
$root = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$oldPath = $env:PATH
$oldFlags = $env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS
$oldPythonEncoding = $env:PYTHONIOENCODING
Push-Location -LiteralPath $root
try {
    $env:PYTHONIOENCODING = 'utf-8'
    if (-not (Get-Command 'cmake.exe' -ErrorAction SilentlyContinue)) {
        $vswhere = Join-Path ([Environment]::GetFolderPath('ProgramFilesX86')) 'Microsoft Visual Studio\Installer\vswhere.exe'
        if (Test-Path -LiteralPath $vswhere) {
            $vs = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.CMake.Project -property installationPath
            if ($vs) {
                $cmake = Join-Path $vs 'Common7\IDE\CommonExtensions\Microsoft\CMake'
                $env:PATH = "$cmake\CMake\bin;$cmake\Ninja;$env:PATH"
            }
        }
    }
    $version = (Select-String -LiteralPath 'Cargo.toml' -Pattern '^version\s*=\s*"([^"]+)"').Matches[0].Groups[1].Value
    $payload = Join-Path $root 'dist'
    $generated = Join-Path $root 'target\installer'
    New-Item -ItemType Directory -Path $payload,$generated -Force | Out-Null
    $env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS = '-Ctarget-feature=+crt-static'
    & cargo build --release --bins --locked --target x86_64-pc-windows-msvc --target-dir target/portable -j $Jobs
    if ($LASTEXITCODE) { throw '程序构建失败' }
    $native = Join-Path $generated 'native'
    New-Item -ItemType Directory -Path $native -Force | Out-Null
    Copy-Item -LiteralPath 'target\portable\x86_64-pc-windows-msvc\release\bucolic-desktop.exe' -Destination (Join-Path $native 'Bucolic.exe') -Force
    Copy-Item -LiteralPath 'target\portable\x86_64-pc-windows-msvc\release\bucolic-cli.exe','LICENSE','docs\使用说明.html' -Destination $native -Force
    $params = @('packaging\prepare.py', $native)
    if ($Installer) { $params += $generated }
    & $Python @params
    if ($LASTEXITCODE) { throw '准备第三方许可或安装资源失败' }

    $files = @('Bucolic.exe','bucolic-cli.exe','使用说明.html','LICENSE','第三方许可.txt')
    $upxTool = (Get-Command $Upx -CommandType Application -ErrorAction Stop).Source
    $zipTool = (Get-Command $SevenZip -CommandType Application -ErrorAction Stop).Source
    foreach ($file in $files) {
        Copy-Item -LiteralPath (Join-Path $native $file) -Destination $payload -Force
    }
    # 保留地址随机化需要的重定位信息和系统图标。仅对免安装程序做额外压缩。
    $programs = @('Bucolic.exe','bucolic-cli.exe') | ForEach-Object { Join-Path $payload $_ }
    & $upxTool --best --lzma --strip-relocs=0 --compress-icons=0 @programs
    if ($LASTEXITCODE) { throw '单文件程序压缩失败' }
    & $upxTool -t @programs
    if ($LASTEXITCODE) { throw '单文件程序压缩校验失败' }
    & $programs[1] --help | Out-Null
    if ($LASTEXITCODE) { throw '压缩后的命令行程序未能运行' }
    $zip = Join-Path $payload 'Bucolic-Windows-x64.zip'
    $paths = $files | ForEach-Object { Join-Path $payload $_ }
    # 双层压缩不一定更小，两种打包方式均验证后再选体积较小的成品。
    $options = foreach ($folder in @($native, $payload)) {
        $candidate = Join-Path $generated "$([IO.Path]::GetFileName($folder)).zip"
        if (Test-Path -LiteralPath $candidate) { Remove-Item -LiteralPath $candidate }
        Push-Location -LiteralPath $folder
        try {
            & $zipTool a -tzip -mm=Deflate -mx=9 -mfb=258 -mpass=15 -mmt=2 $candidate @files | Out-Null
            if ($LASTEXITCODE) { throw '免安装包压缩失败' }
            & $zipTool t $candidate | Out-Null
            if ($LASTEXITCODE) { throw '免安装包校验失败' }
            Get-Item -LiteralPath $candidate
        } finally { Pop-Location }
    }
    Copy-Item -LiteralPath ($options | Sort-Object Length | Select-Object -First 1).FullName -Destination $zip -Force
    $artifacts = @($paths) + @($zip)
    if ($Installer) {
        if (-not $Wix -or -not $WixUI) {
            throw '制作安装包需要通过 -Wix 和 -WixUI 指定 WiX 4 工具和界面扩展，详见 README.md'
        }
        $msi = Join-Path $payload 'Bucolic-Windows-x64.msi'
        & $Wix build 'packaging\Bucolic.wxs' -arch x64 -culture zh-CN -ext $WixUI -d "ProductVersion=$version" -d "Payload=$native" -d "Generated=$generated" -intermediatefolder (Join-Path $generated 'obj') -pdbtype none -out $msi
        if ($LASTEXITCODE) { throw '安装包生成失败' }
        $artifacts += $msi
    }
    if (Test-Path -LiteralPath (Join-Path $root '.git')) {
        # 只打包 Git 索引中的正式文件，不包含工作目录里的测试样本或个人配置。
        & git diff --quiet
        if ($LASTEXITCODE) { throw '工作区和 Git 索引有差异。请先确认要打包的源代码已全部暂存。' }
        $tree = & git write-tree
        if ($LASTEXITCODE) { throw '无法读取 Git 暂存内容' }
        $source = Join-Path $payload 'Bucolic-Source.zip'
        & git archive --format=zip -9 --prefix=Bucolic/ --output=$source $tree
        if ($LASTEXITCODE) { throw '源码包生成失败' }
        $artifacts += $source
    }
    $hashes = foreach ($item in $artifacts) {
        $digest = (Get-FileHash -Algorithm SHA256 -LiteralPath $item).Hash.ToLowerInvariant()
        "$digest  $([IO.Path]::GetFileName($item))"
    }
    Set-Content -LiteralPath (Join-Path $payload 'SHA256SUMS.txt') -Value $hashes -Encoding utf8NoBOM
    Get-Item -LiteralPath $artifacts | Format-Table Name,Length
} finally {
    Pop-Location
    $env:PATH = $oldPath
    $env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS = $oldFlags
    $env:PYTHONIOENCODING = $oldPythonEncoding
}
