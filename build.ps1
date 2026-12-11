# Builds the editor, then the installer that embeds it, into dist\XL-Setup.exe.
cargo build --release -p xl
if ($LASTEXITCODE) { exit $LASTEXITCODE }
cargo build --release -p xl-setup
if ($LASTEXITCODE) { exit $LASTEXITCODE }
New-Item -ItemType Directory -Force dist | Out-Null
Copy-Item target\release\xl-setup.exe dist\XL-Setup.exe -Force
Write-Host "Installer: dist\XL-Setup.exe"
