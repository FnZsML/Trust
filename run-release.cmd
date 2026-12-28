@echo off
set CARGO_HOME=C:\rust\cargo
set RUSTUP_HOME=C:\rust\rustup
set CARGO_TARGET_DIR=C:\twindesk-rust-target
set TMP=C:\twindesk-rust-tmp
set TEMP=C:\twindesk-rust-tmp
set PATH=C:\rust\cargo\bin;C:\winlibs\mingw64\bin;%PATH%
if not exist "C:\twindesk-rust-target\release\trust.exe" (
    cargo build --release -j 2
)
start "" "C:\twindesk-rust-target\release\trust.exe"
