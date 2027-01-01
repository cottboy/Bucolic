#Requires -Version 7.2
[CmdletBinding()]
param(
    [switch]$Installer,
    [string]$Python = 'python',
    [string]$Upx = 'upx',
    [string]$SevenZip = '7z',
    [string]$Wix,
    [string]$WixUI,
    # 默认用满全部逻辑处理器。
    [ValidateRange(1, 256)][int]$Jobs = [Environment]::ProcessorCount
)

# 启动外部程序后不等待，让互不依赖的几件事同时跑。输出照常进入控制台或日志。
function Start-Tool([string]$File, [string[]]$Arguments, [string]$In = $PWD.Path) {
    $start = [Diagnostics.ProcessStartInfo]::new($File)
    $start.UseShellExecute = $false
    $start.WorkingDirectory = $In
    foreach ($argument in $Arguments) { $start.ArgumentList.Add($argument) }
    [Diagnostics.Process]::Start($start)
}

# 等所有同时启动的程序结束再检查结果，失败时不会有程序留在后台继续跑。
function Wait-Tools([hashtable[]]$Running) {
    foreach ($task in $Running) { $task.Process.WaitForExit() }
    foreach ($task in $Running) {
        if ($task.Process.ExitCode) { throw $task.Failure }
    }
}

$ErrorActionPreference = 'Stop'
$root = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$oldPath = $env:PATH
$oldFlags = $env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS
$oldPythonEncoding = $env:PYTHONIOENCODING
Push-Location -LiteralPath $root
try {
    $env:PYTHONIOENCODING = 'utf-8'
    # 只打包 Git 索引中的正式文件，不包含工作目录里的测试样本或个人配置。
    $tree = $null
    if (Test-Path -LiteralPath (Join-Path $root '.git')) {
        & git diff --quiet
        if ($LASTEXITCODE) { throw '工作区和 Git 索引有差异。请先确认要打包的源代码已全部暂存。' }
        $tree = & git write-tree
        if ($LASTEXITCODE) { throw '无法读取 Git 暂存内容' }
    }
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
    $zip = Join-Path $payload 'Bucolic-Windows-x64.zip'
    $paths = $files | ForEach-Object { Join-Path $payload $_ }
    # 双层压缩不一定更小，两种打包方式均验证后再选体积较小的成品。
    $zipArgs = @('a','-tzip','-mm=Deflate','-mx=9','-mfb=258','-mpass=15','-mmt=2')
    $nativeZip = Join-Path $generated 'native.zip'
    $distZip = Join-Path $generated 'dist.zip'
    foreach ($candidate in $nativeZip,$distZip) {
        if (Test-Path -LiteralPath $candidate) { Remove-Item -LiteralPath $candidate }
    }
    # 保留地址随机化需要的重定位信息和系统图标。仅对免安装程序做额外压缩。
    # 压缩程序、给未压缩的原包打 ZIP、生成安装包和导出源码包互不依赖，同时进行。
    $upxArgs = @('--best','--lzma','--strip-relocs=0','--compress-icons=0')
    $compress = @(
        @{ Process = Start-Tool $upxTool ($upxArgs + (Join-Path $payload 'Bucolic.exe')); Failure = '单文件程序压缩失败' }
        @{ Process = Start-Tool $upxTool ($upxArgs + (Join-Path $payload 'bucolic-cli.exe')); Failure = '单文件程序压缩失败' }
    )
    $others = @(
        @{ Process = Start-Tool $zipTool ($zipArgs + $nativeZip + $files) $native; Failure = '免安装包压缩失败' }
    )
    if ($Installer) {
        if (-not $Wix -or -not $WixUI) {
            throw '制作安装包需要通过 -Wix 和 -WixUI 指定 WiX 4 工具和界面扩展，详见 README.md'
        }
        $msi = Join-Path $payload 'Bucolic-Windows-x64.msi'
        $wixArgs = @('build','packaging\Bucolic.wxs','-arch','x64','-culture','zh-CN','-ext',$WixUI,
            '-d',"ProductVersion=$version",'-d',"Payload=$native",'-d',"Generated=$generated",
            '-intermediatefolder',(Join-Path $generated 'obj'),'-pdbtype','none','-out',$msi)
        $others += @{ Process = Start-Tool $Wix $wixArgs; Failure = '安装包生成失败' }
    }
    if ($tree) {
        $source = Join-Path $payload 'Bucolic-Source.zip'
        $others += @{ Process = Start-Tool git @('archive','--format=zip','-9','--prefix=Bucolic/',"--output=$source",$tree); Failure = '源码包生成失败' }
    }
    Wait-Tools $compress
    $programs = @('Bucolic.exe','bucolic-cli.exe') | ForEach-Object { Join-Path $payload $_ }
    & $upxTool -t @programs
    if ($LASTEXITCODE) { throw '单文件程序压缩校验失败' }
    & $programs[1] --help | Out-Null
    if ($LASTEXITCODE) { throw '压缩后的命令行程序未能运行' }
    # 压缩后的程序包要等压缩结束才能打 ZIP。
    $others += @{ Process = Start-Tool $zipTool ($zipArgs + $distZip + $files) $payload; Failure = '免安装包压缩失败' }
    Wait-Tools $others
    foreach ($candidate in $nativeZip,$distZip) {
        & $zipTool t $candidate | Out-Null
        if ($LASTEXITCODE) { throw '免安装包校验失败' }
    }
    Copy-Item -LiteralPath (Get-Item -LiteralPath $nativeZip,$distZip | Sort-Object Length | Select-Object -First 1).FullName -Destination $zip -Force
    $artifacts = @($paths) + @($zip)
    if ($Installer) { $artifacts += $msi }
    if ($tree) { $artifacts += $source }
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
