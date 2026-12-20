$ErrorActionPreference = 'Stop'
$projectRoot = Split-Path -Parent $MyInvocation.MyCommand.Path
$rustRoots = @(
    (Join-Path $projectRoot '.rust-local'),
    (Join-Path (Split-Path -Parent $projectRoot) '.rust-local')
)
$rustRoot = $rustRoots | Where-Object {
    Test-Path (Join-Path $_ 'rustup\toolchains\stable-x86_64-pc-windows-msvc\bin\cargo.exe') -PathType Leaf
} | Select-Object -First 1

if ($rustRoot) {
    $cargoHome = Join-Path $rustRoot 'cargo'
    $rustupHome = Join-Path $rustRoot 'rustup'
    $toolchainBin = Join-Path $rustupHome 'toolchains\stable-x86_64-pc-windows-msvc\bin'
    $projectCargo = Join-Path $toolchainBin 'cargo.exe'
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

throw "Rust Cargo was not found. Install Rust stable or restore the project's .rust-local toolchain."
