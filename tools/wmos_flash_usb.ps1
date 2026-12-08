<#
.SYNOPSIS
    WMOS v27.0.0 Safe Windows USB Bootable Disk Flasher (PowerShell 5.1+ / 7+).

.DESCRIPTION
    Writes a bootable WMOS GPT+FAT32 raw image (`wmos.img`) onto a removable USB flash drive
    so any x86_64 Windows PC can boot WMOS directly from USB (UEFI or Legacy BIOS) and
    optionally install WMOS onto its internal SATA/NVMe drive via `hwcheck` + `install`.

    SAFETY GUARANTEES:
      - Strictly filters disks to BusType -eq 'USB', IsBoot -eq $false, IsSystem -eq $false.
      - Refuses to list or write internal NVMe/SATA/RAID/OS drives under any circumstance.
      - Validates `wmos.img` GPT signature ("EFI PART") and optional SHA256SUMS.txt before writing.
      - Requires explicit Administrator privilege and interactive typed "YES" confirmation.
      - Reads back LBA 0 (Protective MBR 0x55AA) and LBA 1 (GPT Header) after flashing.

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File .\tools\wmos_flash_usb.ps1 -ListOnly

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File .\tools\wmos_flash_usb.ps1 -ImagePath .\wmos.img

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File .\tools\wmos_flash_usb.ps1 -Download
#>
[CmdletBinding()]
param(
    [string]$ImagePath = ".\wmos.img",
    [int]$DiskNumber = -1,
    [switch]$Download,
    [switch]$ListOnly,
    [switch]$SkipHashCheck
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$ReleaseImgUrl = "https://github.com/wmsir/wmos/releases/latest/download/wmos.img"
$ReleaseShaUrl = "https://github.com/wmsir/wmos/releases/latest/download/SHA256SUMS.txt"

function Test-IsAdmin {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = New-Object Security.Principal.WindowsPrincipal($identity)
    return $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

function Get-SafeUsbDisks {
    $disks = Get-Disk | Where-Object {
        $_.BusType -eq 'USB' -and
        $_.IsBoot -eq $false -and
        $_.IsSystem -eq $false -and
        $_.Size -ge 64MB
    } | Sort-Object Number
    return @($disks)
}

Write-Host "=================================================================" -ForegroundColor Cyan
Write-Host " WMOS v27.0.0 Windows USB Bootable Disk Flasher (Safe USB Only)  " -ForegroundColor Cyan
Write-Host "=================================================================" -ForegroundColor Cyan

$usbDisks = @(Get-SafeUsbDisks)
if ($usbDisks.Count -eq 0) {
    Write-Host "[!] 未检测到可用的可移动 USB U 盘 (BusType=USB, 非系统启动盘)。" -ForegroundColor Yellow
    Write-Host "    请插入容量 >= 128 MB 的空 U 盘后重试。" -ForegroundColor Yellow
    if ($ListOnly) { exit 0 }
    exit 1
}

Write-Host "`n检测到的安全 USB 设备 (已自动屏蔽全部内置 SATA/NVMe 系统盘):" -ForegroundColor Green
foreach ($d in $usbDisks) {
    $gb = [Math]::Round($d.Size / 1GB, 2)
    $vols = @(Get-Partition -DiskNumber $d.Number -ErrorAction SilentlyContinue |
        Where-Object { $_.DriveLetter } |
        ForEach-Object { "$($_.DriveLetter):" })
    $volStr = if ($vols.Count -gt 0) { ($vols -join ", ") } else { "(无盘符)" }
    Write-Host ("  [Disk {0}] {1,-32} {2,7:N2} GB  盘符: {3,-10} 分区: {4}" -f $d.Number, $d.FriendlyName, $gb, $volStr, $d.PartitionStyle)
}

if ($ListOnly) {
    Write-Host "`n提示: 使用管理员身份运行以下指令开始写入:" -ForegroundColor Cyan
    Write-Host "  powershell -ExecutionPolicy Bypass -File .\tools\wmos_flash_usb.ps1 -ImagePath .\wmos.img" -ForegroundColor White
    exit 0
}

if (-not (Test-IsAdmin)) {
    Write-Error "写入原始磁盘扇区需要管理员权限！请右键 PowerShell 选择「以管理员身份运行」后再执行本脚本。"
    exit 1
}

if ($Download) {
    Write-Host "`n[1/4] 正在从 GitHub Releases 下载最新 WMOS wmos.img 与 SHA256SUMS.txt ..." -ForegroundColor Cyan
    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
    Invoke-WebRequest -Uri $ReleaseImgUrl -OutFile $ImagePath -UseBasicParsing
    $shaLocal = Join-Path (Split-Path -Parent (Resolve-Path $ImagePath)) "SHA256SUMS.txt"
    try {
        Invoke-WebRequest -Uri $ReleaseShaUrl -OutFile $shaLocal -UseBasicParsing
    } catch {
        Write-Warning "无法下载 SHA256SUMS.txt，将跳过自动哈希比对。"
    }
}

if (-not (Test-Path -LiteralPath $ImagePath)) {
    Write-Error "找不到镜像文件: $ImagePath 。请先从 GitHub Releases 下载 wmos.img，或附加 -Download 参数自动下载。"
    exit 1
}

$resolvedImg = (Resolve-Path -LiteralPath $ImagePath).Path
$imgInfo = Get-Item -LiteralPath $resolvedImg
if ($imgInfo.Length -lt 40MB) {
    Write-Error "镜像体积异常 ($($imgInfo.Length) 字节)，有效 wmos.img 应 >= 64 MiB。"
    exit 1
}

# Verify GPT header magic ("EFI PART") at LBA 1 (byte offset 512)
$hdrBytes = New-Object byte[] 1024
$fsCheck = [System.IO.File]::OpenRead($resolvedImg)
try {
    $null = $fsCheck.Read($hdrBytes, 0, 1024)
} finally {
    $fsCheck.Close()
}
$gptSig = [System.Text.Encoding]::ASCII.GetString($hdrBytes, 512, 8)
if ($hdrBytes[510] -ne 0x55 -or $hdrBytes[511] -ne 0xAA -or $gptSig -ne "EFI PART") {
    Write-Error "镜像校验失败: $resolvedImg 不是有效的 WMOS GPT/UEFI 启动镜像 (LBA1='$gptSig')。"
    exit 1
}
Write-Host ("`n[1/4] 镜像校验通过: {0} ({1:N2} MiB, GPT 'EFI PART' OK)" -f $resolvedImg, ($imgInfo.Length / 1MB)) -ForegroundColor Green

# Optional SHA-256 verification against sibling SHA256SUMS.txt
if (-not $SkipHashCheck) {
    $shaFile = Join-Path (Split-Path -Parent $resolvedImg) "SHA256SUMS.txt"
    if (Test-Path -LiteralPath $shaFile) {
        $matchLine = Select-String -Path $shaFile -Pattern '\bwmos\.img$' | Select-Object -First 1
        if ($matchLine) {
            $expected = ($matchLine.Line.Trim() -split '\s+')[0].ToLowerInvariant()
            $actual = (Get-FileHash -LiteralPath $resolvedImg -Algorithm SHA256).Hash.ToLowerInvariant()
            if ($actual -ne $expected) {
                Write-Error "SHA-256 校验失败! 期望=$expected 实际=$actual"
                exit 1
            }
            Write-Host "      SHA-256 校验通过: $actual" -ForegroundColor Green
        }
    }
}

# Select target USB disk
if ($DiskNumber -lt 0) {
    $rawChoice = Read-Host "`n请输入要写入的目标 USB 磁盘编号 (例如 $($usbDisks[0].Number))"
    if (-not [int]::TryParse($rawChoice.Trim(), [ref]$DiskNumber)) {
        Write-Error "无效的磁盘编号: $rawChoice"
        exit 1
    }
}

$targetDisk = $usbDisks | Where-Object { $_.Number -eq $DiskNumber } | Select-Object -First 1
if (-not $targetDisk) {
    Write-Error "拒绝操作! Disk $DiskNumber 不在安全可移动 USB 列表内（严禁写入内置硬盘或系统启动盘）。"
    exit 1
}
if ($targetDisk.Size -lt $imgInfo.Length) {
    Write-Error "目标 U 盘容量小于镜像大小!"
    exit 1
}

$targetGb = [Math]::Round($targetDisk.Size / 1GB, 2)
Write-Host "`n========================= 最终安全确认 =========================" -ForegroundColor Red
Write-Host ("  目标磁盘: Disk {0} ({1}, {2:N2} GB, BusType={3})" -f $targetDisk.Number, $targetDisk.FriendlyName, $targetGb, $targetDisk.BusType) -ForegroundColor Yellow
Write-Host ("  写入镜像: {0} ({1:N2} MiB)" -f $resolvedImg, ($imgInfo.Length / 1MB)) -ForegroundColor Yellow
Write-Host "  警告: 该 U 盘上的所有现有分区与数据将被彻底清空！" -ForegroundColor Red
Write-Host "================================================================" -ForegroundColor Red

$confirm = Read-Host "确认清空并写入该 USB 设备？请输入大写 YES 继续"
if ($confirm -cne "YES") {
    Write-Host "已取消写入，未对任何磁盘做出修改。" -ForegroundColor Cyan
    exit 0
}

Write-Host "`n[2/4] 正在卸载 USB 现有分区并准备独占写入句柄..." -ForegroundColor Cyan
try {
    Get-Partition -DiskNumber $targetDisk.Number -ErrorAction SilentlyContinue |
        Where-Object { $_.DriveLetter } |
        ForEach-Object {
            Remove-PartitionAccessPath -DiskNumber $targetDisk.Number -PartitionNumber $_.PartitionNumber -AccessPath "$($_.DriveLetter):\" -ErrorAction SilentlyContinue
        }
    Clear-Disk -Number $targetDisk.Number -RemoveData -RemoveOEM -Confirm:$false -ErrorAction SilentlyContinue
} catch {
    Write-Warning "Clear-Disk 提示: $($_.Exception.Message) (继续尝试原始写入)"
}
Start-Sleep -Milliseconds 600

Write-Host "[3/4] 正在以 1 MiB 对齐块写入 \\.\PhysicalDrive$($targetDisk.Number) ..." -ForegroundColor Cyan
$devicePath = "\\.\PhysicalDrive$($targetDisk.Number)"
$chunkSize = 1024 * 1024
$buf = New-Object byte[] $chunkSize
$totalBytes = $imgInfo.Length
$written = [long]0

$inStream = [System.IO.File]::OpenRead($resolvedImg)
$outStream = $null
try {
    $outStream = New-Object System.IO.FileStream(
        $devicePath,
        [System.IO.FileMode]::Open,
        [System.IO.FileAccess]::ReadWrite,
        [System.IO.FileShare]::ReadWrite,
        $chunkSize,
        [System.IO.FileOptions]::WriteThrough
    )
    while ($written -lt $totalBytes) {
        $read = $inStream.Read($buf, 0, $chunkSize)
        if ($read -le 0) { break }
        $aligned = [int]([Math]::Ceiling($read / 512.0) * 512)
        if ($aligned -gt $read) {
            [Array]::Clear($buf, $read, $aligned - $read)
        }
        $outStream.Write($buf, 0, $aligned)
        $written += $read
        $pct = [int](($written * 100) / $totalBytes)
        Write-Progress -Activity "Flashing WMOS v27.0.0 to USB Disk $($targetDisk.Number)" -Status "$pct% ($([Math]::Round($written/1MB,1)) / $([Math]::Round($totalBytes/1MB,1)) MiB)" -PercentComplete $pct
    }
    $outStream.Flush()
    Write-Progress -Activity "Flashing WMOS v27.0.0 to USB Disk $($targetDisk.Number)" -Completed

    Write-Host "[4/4] 正在回读校验 LBA 0 (Protective MBR) 与 LBA 1 (GPT Header)..." -ForegroundColor Cyan
    $verify = New-Object byte[] 1024
    $null = $outStream.Seek(0, [System.IO.SeekOrigin]::Begin)
    $null = $outStream.Read($verify, 0, 1024)
    $vSig = [System.Text.Encoding]::ASCII.GetString($verify, 512, 8)
    if ($verify[510] -ne 0x55 -or $verify[511] -ne 0xAA -or $vSig -ne "EFI PART") {
        throw "回读校验失败! 写入后的 LBA 1 签名='$vSig'"
    }
} finally {
    if ($outStream) { $outStream.Close() }
    $inStream.Close()
}

Write-Host "`n=================================================================" -ForegroundColor Green
Write-Host " 写入成功！WMOS v27.0.0 启动 U 盘已制作完成！" -ForegroundColor Green
Write-Host " 下一步：" -ForegroundColor White
Write-Host "   1. 将 U 盘插入旧 Windows 电脑，开机按 F12 / F2 / Del 进入 BIOS/UEFI" -ForegroundColor White
Write-Host "   2. 关闭 Secure Boot，并将硬盘模式设为 AHCI (非 Intel RST/RAID)" -ForegroundColor White
Write-Host "   3. 从该 U 盘 (UEFI 模式优先) 启动进入 WMOS 桌面" -ForegroundColor White
Write-Host "   4. 打开终端运行 hwcheck 检查硬件，确认后运行 install nvme --yes 或 install ahci --yes 安装到本机硬盘！" -ForegroundColor White
Write-Host "=================================================================" -ForegroundColor Green
