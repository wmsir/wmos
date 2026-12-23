<#
.SYNOPSIS
    WMOS v64.0.0 One-Click Native Windows Installation Wizard Launcher.

.DESCRIPTION
    Checks for Python 3 and tkinter, optionally offers UAC elevation before raw USB
    flashing or dual-boot operations, and launches tools\wmos_installer_gui.py --gui.
    Falls back gracefully to tools\wmos_flash_usb.ps1 when Python or tkinter is missing
    or when the caller passes -FallbackUsb.

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File .\tools\wmos_install_wizard.ps1

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File .\tools\wmos_install_wizard.ps1 -FallbackUsb -ImagePath .\wmos.img

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File .\tools\wmos_install_wizard.ps1 -SelfTest
#>
[CmdletBinding()]
param(
    [string]$ImagePath = "",
    [switch]$Elevate,
    [switch]$FallbackUsb,
    [switch]$SelfTest
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$WizardVersion = "64.0.0"
$ScriptDir = if ($PSScriptRoot) { $PSScriptRoot } else { Split-Path -Parent $MyInvocation.MyCommand.Path }
$GuiScript = Join-Path $ScriptDir "wmos_installer_gui.py"
$UsbFallbackScript = Join-Path $ScriptDir "wmos_flash_usb.ps1"

function Test-IsAdmin {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = New-Object Security.Principal.WindowsPrincipal($identity)
    return $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

function Find-Python3 {
    foreach ($candidate in @("python", "python3", "py")) {
        $cmd = Get-Command $candidate -ErrorAction SilentlyContinue
        if (-not $cmd) {
            continue
        }
        try {
            $verArgs = if ($candidate -eq "py") { @("-3", "-c", "import sys; print(sys.version_info[0])") } else { @("-c", "import sys; print(sys.version_info[0])") }
            $out = & $cmd.Source @verArgs 2>$null
            if ($LASTEXITCODE -eq 0 -and ($out -join "").Trim() -eq "3") {
                return [PSCustomObject]@{
                    Exe = $cmd.Source
                    PrefixArgs = $(if ($candidate -eq "py") { @("-3") } else { @() })
                }
            }
        } catch {
            continue
        }
    }
    return $null
}

function Test-Tkinter {
    param(
        [Parameter(Mandatory = $true)]$PythonInfo
    )
    try {
        $probeArgs = @($PythonInfo.PrefixArgs) + @("-c", "import tkinter")
        $null = & $PythonInfo.Exe @probeArgs 2>$null
        return ($LASTEXITCODE -eq 0)
    } catch {
        return $false
    }
}

function Invoke-SelfElevated {
    param(
        [string]$SelfPath,
        [string]$ImgArg,
        [switch]$UseFallback
    )
    $argList = @(
        "-NoProfile",
        "-ExecutionPolicy", "Bypass",
        "-File", "`"$SelfPath`""
    )
    if ($ImgArg) {
        $argList += @("-ImagePath", "`"$ImgArg`"")
    }
    if ($UseFallback) {
        $argList += "-FallbackUsb"
    }
    Start-Process -FilePath "powershell.exe" -Verb RunAs -ArgumentList $argList | Out-Null
}

function Invoke-UsbFallback {
    param(
        [string]$ImgArg,
        [bool]$IsAdmin
    )
    if (-not (Test-Path -LiteralPath $UsbFallbackScript)) {
        Write-Error "Fallback USB flasher not found: $UsbFallbackScript"
        exit 1
    }

    Write-Host "[wmos-wizard] Falling back to PowerShell USB flasher: $UsbFallbackScript" -ForegroundColor Yellow
    if (-not $IsAdmin) {
        $choice = Read-Host "Raw USB writing requires Administrator rights. [E] Elevate with UAC, [L] List USB drives only, [Q] Quit"
        switch ($choice.Trim().ToUpperInvariant()) {
            "E" {
                Invoke-SelfElevated -SelfPath $PSCommandPath -ImgArg $ImgArg -UseFallback
                exit 0
            }
            "L" {
                & powershell.exe -NoProfile -ExecutionPolicy Bypass -File $UsbFallbackScript -ListOnly
                exit $LASTEXITCODE
            }
            default {
                Write-Host "[wmos-wizard] Cancelled." -ForegroundColor Cyan
                exit 0
            }
        }
    }

    $flashArgs = @("-NoProfile", "-ExecutionPolicy", "Bypass", "-File", $UsbFallbackScript)
    if ($ImgArg) {
        $flashArgs += @("-ImagePath", $ImgArg)
    }
    & powershell.exe @flashArgs
    exit $LASTEXITCODE
}

Write-Host "=================================================================" -ForegroundColor Cyan
Write-Host "  WMOS v$WizardVersion Windows One-Click Installation Wizard     " -ForegroundColor Cyan
Write-Host "=================================================================" -ForegroundColor Cyan

$isAdmin = Test-IsAdmin
$py = Find-Python3
$hasTk = if ($py) { Test-Tkinter -PythonInfo $py } else { $false }

if ($SelfTest) {
    $guiPresent = Test-Path -LiteralPath $GuiScript
    $usbPresent = Test-Path -LiteralPath $UsbFallbackScript
    Write-Host ("[wmos-wizard] admin={0} python3={1} tkinter={2} gui_script={3} usb_fallback={4}" -f `
        $isAdmin, ([bool]$py), $hasTk, $guiPresent, $usbPresent)
    if (-not $guiPresent -or -not $usbPresent) {
        Write-Error "Missing required installer helper script(s)."
        exit 1
    }
    Write-Host "WMOS_INSTALL_WIZARD_PS1_CHECK_OK"
    exit 0
}

if ($Elevate -and -not $isAdmin) {
    Write-Host "[wmos-wizard] Requesting Administrator elevation via UAC..." -ForegroundColor Yellow
    Invoke-SelfElevated -SelfPath $PSCommandPath -ImgArg $ImagePath -UseFallback:$FallbackUsb
    exit 0
}

if ($FallbackUsb) {
    Invoke-UsbFallback -ImgArg $ImagePath -IsAdmin $isAdmin
}

if (-not $py) {
    Write-Host "[wmos-wizard] Python 3 was not detected on PATH." -ForegroundColor Yellow
    Invoke-UsbFallback -ImgArg $ImagePath -IsAdmin $isAdmin
}

if (-not $hasTk) {
    Write-Host "[wmos-wizard] Python 3 found ($($py.Exe)), but tkinter is unavailable." -ForegroundColor Yellow
    Invoke-UsbFallback -ImgArg $ImagePath -IsAdmin $isAdmin
}

if (-not (Test-Path -LiteralPath $GuiScript)) {
    Write-Host "[wmos-wizard] GUI installer script missing ($GuiScript)." -ForegroundColor Yellow
    Invoke-UsbFallback -ImgArg $ImagePath -IsAdmin $isAdmin
}

if (-not $isAdmin) {
    Write-Host "[wmos-wizard] Note: Running without Administrator rights." -ForegroundColor Yellow
    Write-Host "              Hardware check & dry-run work directly; raw USB flashing / dual-boot require UAC." -ForegroundColor Gray
    $ans = Read-Host "Press [E] to relaunch elevated via UAC, [Enter] to continue, or [Q] to quit"
    if ($ans.Trim().ToUpperInvariant() -eq "E") {
        Invoke-SelfElevated -SelfPath $PSCommandPath -ImgArg $ImagePath
        exit 0
    }
    if ($ans.Trim().ToUpperInvariant() -eq "Q") {
        exit 0
    }
}

Write-Host "[wmos-wizard] Launching WMOS GUI Installer ($($py.Exe))..." -ForegroundColor Green
$runArgs = @($py.PrefixArgs) + @($GuiScript, "--gui")
& $py.Exe @runArgs
$rc = $LASTEXITCODE
if ($rc -ne 0) {
    Write-Host "[wmos-wizard] GUI exited with code $rc; offering PowerShell USB fallback." -ForegroundColor Yellow
    Invoke-UsbFallback -ImgArg $ImagePath -IsAdmin $isAdmin
}
exit 0
