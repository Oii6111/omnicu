$ErrorActionPreference = 'Stop'
$projectRoot = Split-Path -Parent $MyInvocation.MyCommand.Path
$rustRoot = Join-Path $projectRoot '.rust-local'
$cargoHome = Join-Path $rustRoot 'cargo'
$rustupHome = Join-Path $rustRoot 'rustup'
$toolchainBin = Join-Path $rustupHome 'toolchains\stable-x86_64-pc-windows-msvc\bin'
$projectCargo = Join-Path $toolchainBin 'cargo.exe'

if (Test-Path $projectCargo) {
    $env:CARGO_HOME = $cargoHome
    $env:RUSTUP_HOME = $rustupHome
    $env:Path = "$toolchainBin;$cargoHome\bin;$env:Path"
    & $projectCargo run --locked @args
    exit $LASTEXITCODE
}

$systemCargo = Get-Command cargo -ErrorAction SilentlyContinue
if ($null -ne $systemCargo) {
    & $systemCargo.Source run --locked @args
    exit $LASTEXITCODE
}

throw "找不到 Rust Cargo。请安装 Rust stable，或把项目内 .rust-local 工具链恢复后再运行。"
