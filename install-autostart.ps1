# TwinDesk + Tailscale Auto-Start Installer (PC & Laptop)
# Jalankan sebagai Administrator agar Tailscale Unattended Mode aktif sebelum login Windows.

param(
    [string]$ExePath = ""
)

if (-not $ExePath) {
    $candidates = @(
        "C:\twindesk-rust-target\release\trust.exe",
        "$env:USERPROFILE\Downloads\trust.exe",
        "$PSScriptRoot\trust.exe"
    )
    $ExePath = $candidates | Where-Object { Test-Path $_ } | Select-Object -First 1
}

if (-not $ExePath -or -not (Test-Path $ExePath)) {
    Write-Error "trust.exe tidak ditemukan. Berikan path via -ExePath 'C:\path\trust.exe'"
    exit 1
}

$workDir = Split-Path -Parent $ExePath
$isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)

# 1. Tailscale: pastikan service Automatic & aktifkan Unattended Mode (konek sebelum login Windows)
if ($isAdmin) {
    try {
        Set-Service -Name "Tailscale" -StartupType Automatic -ErrorAction SilentlyContinue
        Start-Service -Name "Tailscale" -ErrorAction SilentlyContinue
        & tailscale set --unattended
        Write-Host "[OK] Tailscale Unattended Mode aktif (konek otomatis saat boot sebelum login)." -ForegroundColor Green
    } catch {
        Write-Warning "Gagal set Tailscale unattended: $_"
    }
} else {
    Write-Warning "[INFO] Jalankan script ini sebagai Administrator untuk mengaktifkan 'tailscale set --unattended' (konek sebelum login)."
}

# 2. Trust: Task Scheduler At Logon (harus di user session agar GUI & mouse/keyboard hook berfungsi)
$taskName = "Trust-AutoStart"
$action = New-ScheduledTaskAction -Execute $ExePath -WorkingDirectory $workDir
$trigger = New-ScheduledTaskTrigger -AtLogOn -User $env:USERNAME
$trigger.Delay = "PT3S"
$settings = New-ScheduledTaskSettingsSet `
    -AllowStartIfOnBatteries `
    -DontStopIfGoingOnBatteries `
    -ExecutionTimeLimit (New-TimeSpan -Days 0) `
    -RestartCount 3 `
    -RestartInterval (New-TimeSpan -Minutes 1)

$runLevel = if ($isAdmin) { "Highest" } else { "Limited" }
Register-ScheduledTask `
    -TaskName $taskName `
    -Action $action `
    -Trigger $trigger `
    -Settings $settings `
    -RunLevel $runLevel `
    -Description "Auto-start TwinDesk KVM saat logon" `
    -Force | Out-Null

Write-Host "[OK] Task Scheduler '$taskName' terdaftar (RunLevel=$runLevel) -> $ExePath" -ForegroundColor Green
