#Requires -Version 5.1
<#
.SYNOPSIS
    Pre-upload performance regression benchmark & persistent logger for Vitro (PERF_LOG.md).

.DESCRIPTION
    Rebuilds the release binary (unless -SkipBuild is passed), runs the full Vitro benchmark
    suite (Cold HW D3D11, Cold WARP, Warm Standby IPC, and installed Competitor viewers via
    benches\startup_race.ps1), plus the collapsible "For Nerds" deep suite (QPC phase breakdown,
    live 4K rapid-scroll RAM & double-click stress test, pure-Rust decode microbenchmarks, and
    hard CI invariant checks), compares every metric against the v0.1.0 baseline, and prepends
    a clean structured entry to PERF_LOG.md.

.PARAMETER Label
    Human-readable description for this logged build (e.g. "v0.2.0 — RAM & Scroll Fix").
    Defaults to the current git commit subject.

.PARAMETER ColdRuns
    Number of Cold HW D3D11 (and competitor) iterations (default: 10).

.PARAMETER WarmRuns
    Number of Warm Standby IPC iterations (default: 10).

.PARAMETER WarpRuns
    Number of Cold WARP iterations (default: 5).

.PARAMETER SkipBuild
    Reuse the existing target\release\vitro.exe instead of running cargo build --release.

.PARAMETER SkipCompetitors
    Skip benchmarking installed third-party image viewers (faster for quick local checks).

.PARAMETER SkipNerdStats
    Skip the extra "For Nerds" 4K rapid-scroll RAM stress test and decode microbenchmarks.

.PARAMETER NoWriteLog
    Print the formatted Markdown report to stdout without modifying PERF_LOG.md.

.PARAMETER LogPath
    Path to the persistent Markdown log (default: <repo>\PERF_LOG.md).

.EXAMPLE
    .\benches\record_perf_log.ps1 -Label "v0.2.0 — Scroll RAM & Click Fix"

.EXAMPLE
    .\benches\record_perf_log.ps1 -SkipCompetitors -ColdRuns 5 -WarmRuns 5
#>
[CmdletBinding()]
param(
    [string]$Label = '',
    [string]$ImagePath = '',
    [ValidateRange(1, 100)]
    [int]$ColdRuns = 10,
    [ValidateRange(0, 100)]
    [int]$WarmRuns = 10,
    [ValidateRange(1, 100)]
    [int]$WarpRuns = 5,
    [switch]$SkipBuild,
    [switch]$SkipCompetitors,
    [switch]$SkipNerdStats,
    [switch]$NoWriteLog,
    [string]$LogPath = ''
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$RepoRoot  = Split-Path -Parent $ScriptDir
$ExePath   = Join-Path $RepoRoot 'target\release\vitro.exe'
$RacePs1   = Join-Path $ScriptDir 'startup_race.ps1'

if ([string]::IsNullOrWhiteSpace($LogPath)) {
    $LogPath = Join-Path $RepoRoot 'PERF_LOG.md'
}

# Anchored v0.1.0 baseline (aa200aa, 2026-12-29) for regression deltas
$Baseline = @{
    SizeMb      = 2.34
    WarmP50Ms   = 1.53
    WarpP50Ms   = 33.27
    ColdHwP50Ms = 86.08
    ColdHwRamMb = 70.41
}

function Get-Prop([object]$Obj, [string]$Name) {
    if ($null -eq $Obj) { return $null }
    $p = $Obj.PSObject.Properties[$Name]
    if ($null -eq $p) { return $null }
    return $p.Value
}

function Format-Num([object]$Val, [string]$Unit = '', [int]$Digits = 2) {
    if ($null -eq $Val) { return 'N/A' }
    $s = ([double]$Val).ToString("F$Digits", [System.Globalization.CultureInfo]::InvariantCulture)
    if ($Unit) { return "$s $Unit" }
    return $s
}

function Format-Delta([object]$Current, [double]$Base, [string]$Unit, [double]$WarnPct = 20.0, [double]$WarnAbs = 5.0) {
    if ($null -eq $Current) { return 'N/A' }
    $cur = [double]$Current
    $diff = $cur - $Base
    $pct = if ($Base -gt 0.0) { ($diff / $Base) * 100.0 } else { 0.0 }
    $sign = if ($diff -ge 0) { '+' } else { '' }
    $diffStr = $diff.ToString('F2', [System.Globalization.CultureInfo]::InvariantCulture)
    $pctStr  = $pct.ToString('F1', [System.Globalization.CultureInfo]::InvariantCulture)
    $badge = if ($diff -le 0.0) {
        'FASTER'
    } elseif ($diff -le $WarnAbs -or $pct -le $WarnPct) {
        'CLOSE'
    } else {
        'WATCH'
    }
    return ("{0}{1} {2} ({0}{3}%) [{4}]" -f $sign, $diffStr, $Unit, $pctStr, $badge)
}

function Get-CrateVersion {
    $cargoToml = Get-Content -Raw (Join-Path $RepoRoot 'Cargo.toml')
    if ($cargoToml -match '(?m)^version\s*=\s*"([^"]+)"') {
        return $Matches[1]
    }
    return '0.0.0'
}

function Invoke-FourKScrollStress([string]$VitroBin) {
    Add-Type -AssemblyName System.Drawing
    if (-not ('VitroScrollStress.Win32' -as [type])) {
        Add-Type @"
using System;
using System.Runtime.InteropServices;
namespace VitroScrollStress {
    public static class Win32 {
        [DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr hWnd, uint Msg, IntPtr wParam, IntPtr lParam);
        [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr hWnd, out RECT rc);
        [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
    }
}
"@
    }

    function Run-OneCase([string]$CaseName, [bool]$MixedRes, [bool]$TestDblClick) {
        $tmpDir = Join-Path $env:TEMP ("vitro_perflog_" + $CaseName + "_" + $PID)
        New-Item -ItemType Directory -Path $tmpDir -Force | Out-Null
        try {
            $sizes = @(@(3840,2160), @(3600,2400), @(4000,2250), @(3200,2400), @(3840,2100), @(3500,2300))
            for ($i = 0; $i -lt 22; $i++) {
                $wh = if ($MixedRes) { $sizes[$i % $sizes.Count] } else { @(3840, 2160) }
                $bmp = New-Object System.Drawing.Bitmap($wh[0], $wh[1], [System.Drawing.Imaging.PixelFormat]::Format24bppRgb)
                $g = [System.Drawing.Graphics]::FromImage($bmp)
                $g.Clear([System.Drawing.Color]::FromArgb(($i * 37) % 255, ($i * 73 + 20) % 255, ($i * 113 + 60) % 255))
                $g.Dispose()
                $bmp.Save((Join-Path $tmpDir ("p_{0:D2}.png" -f $i)), [System.Drawing.Imaging.ImageFormat]::Png)
                $bmp.Dispose()
            }

            $proc = Start-Process -FilePath $VitroBin -ArgumentList "`"$(Join-Path $tmpDir 'p_00.png')`"" -PassThru
            $dl = (Get-Date).AddSeconds(10)
            while ($proc.MainWindowHandle -eq 0 -and (Get-Date) -lt $dl) {
                Start-Sleep -Milliseconds 30
                $proc.Refresh()
            }
            if ($proc.MainWindowHandle -eq 0) {
                try { $proc.Kill() } catch {}
                return $null
            }
            $hwnd = $proc.MainWindowHandle
            Start-Sleep -Milliseconds 400

            $wsList   = New-Object System.Collections.Generic.List[double]
            $privList = New-Object System.Collections.Generic.List[double]
            for ($s = 0; $s -lt 20; $s++) {
                [void][VitroScrollStress.Win32]::PostMessageW($hwnd, 0x0100, [IntPtr]0x27, [IntPtr]1)
                [void][VitroScrollStress.Win32]::PostMessageW($hwnd, 0x0101, [IntPtr]0x27, [IntPtr]1)
                Start-Sleep -Milliseconds 70
                $proc.Refresh()
                if (-not $proc.HasExited) {
                    $wsList.Add($proc.WorkingSet64 / 1MB)
                    $privList.Add($proc.PrivateMemorySize64 / 1MB)
                }
            }
            for ($s = 0; $s -lt 10; $s++) {
                [void][VitroScrollStress.Win32]::PostMessageW($hwnd, 0x0100, [IntPtr]0x25, [IntPtr]1)
                [void][VitroScrollStress.Win32]::PostMessageW($hwnd, 0x0101, [IntPtr]0x25, [IntPtr]1)
                Start-Sleep -Milliseconds 70
                $proc.Refresh()
                if (-not $proc.HasExited) {
                    $wsList.Add($proc.WorkingSet64 / 1MB)
                    $privList.Add($proc.PrivateMemorySize64 / 1MB)
                }
            }

            $dblClickOk = $null
            if ($TestDblClick) {
                $rc = New-Object VitroScrollStress.Win32+RECT
                [void][VitroScrollStress.Win32]::GetClientRect($hwnd, [ref]$rc)
                $cx = $rc.Right - 30
                $cy = [int]($rc.Bottom / 2)
                $lp = [IntPtr](($cy -shl 16) -bor ($cx -band 0xFFFF))
                [void][VitroScrollStress.Win32]::PostMessageW($hwnd, 0x0200, [IntPtr]::Zero, $lp)
                Start-Sleep -Milliseconds 50
                for ($c = 0; $c -lt 6; $c++) {
                    $msg = if ($c % 2 -eq 0) { 0x0201 } else { 0x0203 }
                    [void][VitroScrollStress.Win32]::PostMessageW($hwnd, $msg, [IntPtr]1, $lp)
                    [void][VitroScrollStress.Win32]::PostMessageW($hwnd, 0x0202, [IntPtr]::Zero, $lp)
                    Start-Sleep -Milliseconds 80
                }
            }

            Start-Sleep -Milliseconds 600
            $proc.Refresh()
            $finalTitle = $proc.MainWindowTitle
            $idleWs     = $proc.WorkingSet64 / 1MB
            $idlePriv   = $proc.PrivateMemorySize64 / 1MB

            if ($TestDblClick) {
                $dblClickOk = ($finalTitle -like 'p_16.png*')
            }

            [void][VitroScrollStress.Win32]::PostMessageW($hwnd, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero)
            if (-not $proc.WaitForExit(3000)) { try { $proc.Kill() } catch {} }

            return [ordered]@{
                ws_avg_mb    = [math]::Round(($wsList | Measure-Object -Average).Average, 1)
                ws_peak_mb   = [math]::Round(($wsList | Measure-Object -Maximum).Maximum, 1)
                ws_idle_mb   = [math]::Round($idleWs, 1)
                priv_avg_mb  = [math]::Round(($privList | Measure-Object -Average).Average, 1)
                priv_peak_mb = [math]::Round(($privList | Measure-Object -Maximum).Maximum, 1)
                priv_idle_mb = [math]::Round($idlePriv, 1)
                final_title  = $finalTitle
                dbl_click_ok = $dblClickOk
            }
        } finally {
            Remove-Item -Recurse -Force $tmpDir -ErrorAction SilentlyContinue
        }
    }

    Write-Host 'Running Nerd Suite: 4K Rapid-Scroll RAM & Double-Click Stress Test...' -ForegroundColor Cyan
    $same  = Run-OneCase 'same4k'  $false $true
    $mixed = Run-OneCase 'mixed4k' $true  $false
    return [ordered]@{ same_res = $same; mixed_res = $mixed }
}

Push-Location $RepoRoot
try {
    # 1. Build release binary
    if (-not $SkipBuild) {
        Write-Host 'Building release target\release\vitro.exe...' -ForegroundColor Cyan
        & cargo build --release --locked --package vitro-app --bin vitro
        if ($LASTEXITCODE -ne 0) { throw "Release build failed (exit $LASTEXITCODE)" }
    }
    if (-not (Test-Path $ExePath)) {
        throw "Release binary not found at $ExePath"
    }

    $exeInfo   = Get-Item $ExePath
    $sizeBytes = $exeInfo.Length
    $sizeMb    = [math]::Round($sizeBytes / 1MB, 2)
    $version   = Get-CrateVersion
    $gitSha    = (& git rev-parse --short HEAD).Trim()
    $gitBranch = (& git rev-parse --abbrev-ref HEAD).Trim()
    $gitDirty  = [bool](& git status --porcelain)
    $shaLabel  = if ($gitDirty) { "$gitSha-dirty" } else { $gitSha }
    $dateStr   = (Get-Date).ToString('yyyy-MM-dd')

    if ([string]::IsNullOrWhiteSpace($Label)) {
        $Label = (& git log -1 --pretty=%s).Trim()
    }

    # Scratch folder for JSON handoff & deterministic 4K (~0.8 MB) gradient fixture matching v0.1.0
    $tmpRunDir = Join-Path $env:TEMP "vitro_perf_run_$PID"
    New-Item -ItemType Directory -Path $tmpRunDir -Force | Out-Null
    $hwJsonPath   = Join-Path $tmpRunDir 'hw_race.json'
    $warpJsonPath = Join-Path $tmpRunDir 'warp_race.json'

    $benchImagePath = $ImagePath
    if ([string]::IsNullOrWhiteSpace($benchImagePath)) {
        Add-Type -AssemblyName System.Drawing
        $benchImagePath = Join-Path $tmpRunDir 'bench_4k.png'
        $bmp = New-Object System.Drawing.Bitmap(3840, 2160, [System.Drawing.Imaging.PixelFormat]::Format24bppRgb)
        $g = [System.Drawing.Graphics]::FromImage($bmp)
        $brush = New-Object System.Drawing.Drawing2D.LinearGradientBrush(
            (New-Object System.Drawing.Rectangle(0, 0, 3840, 2160)),
            [System.Drawing.Color]::FromArgb(24, 34, 62),
            [System.Drawing.Color]::FromArgb(215, 118, 72),
            35.0
        )
        $g.FillRectangle($brush, 0, 0, 3840, 2160)
        $brush.Dispose()
        $pen = New-Object System.Drawing.Pen([System.Drawing.Color]::FromArgb(200, 240, 245, 255), 6)
        for ($r = 0; $r -lt 8; $r++) {
            $g.DrawEllipse($pen, 240 + $r * 180, 180 + $r * 90, 1600, 1100)
        }
        $pen.Dispose()
        $g.Dispose()
        $bmp.Save($benchImagePath, [System.Drawing.Imaging.ImageFormat]::Png)
        $bmp.Dispose()
    }

    try {
        # 2. Run HW D3D11 Cold + Warm Standby IPC + Competitors via startup_race.ps1
        Write-Host "Running HW D3D11 Cold ($ColdRuns) + Warm IPC ($WarmRuns) + Competitors..." -ForegroundColor Green
        $hwArgs = @{
            VitroExe   = $ExePath
            ImagePath  = $benchImagePath
            ColdRuns   = $ColdRuns
            WarmRuns   = $WarmRuns
            OutputJson = $hwJsonPath
        }
        if ($SkipCompetitors) { $hwArgs['SkipCompetitors'] = $true }
        & $RacePs1 @hwArgs

        # 3. Run Cold WARP (--warp) via startup_race.ps1
        Write-Host "Running Cold WARP ($WarpRuns runs)..." -ForegroundColor Green
        & $RacePs1 -VitroExe $ExePath -ImagePath $benchImagePath -ForceWarp -ColdRuns $WarpRuns -WarmRuns 0 -SkipCompetitors -OutputJson $warpJsonPath

        $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
        $hwData   = [System.IO.File]::ReadAllText($hwJsonPath, $utf8NoBom)   | ConvertFrom-Json
        $warpData = [System.IO.File]::ReadAllText($warpJsonPath, $utf8NoBom) | ConvertFrom-Json

        $vitroHw   = $hwData.results   | Where-Object { $_.viewer -eq 'Vitro' -and $_.mode -like 'Cold Start*' } | Select-Object -First 1
        $vitroWarm = $hwData.results   | Where-Object { $_.viewer -eq 'Vitro' -and $_.mode -like 'Warm*' }       | Select-Object -First 1
        $vitroWarp = $warpData.results | Where-Object { $_.viewer -eq 'Vitro' -and $_.mode -like 'Cold Start*' } | Select-Object -First 1
        $competitors = @($hwData.results | Where-Object { $_.viewer -ne 'Vitro' })

        # 4. Nerd Stats (4K Scroll Stress + Decode Microbenchmarks + Pure-Rust Audit)
        $scrollStress = $null
        $decodeRows   = New-Object System.Collections.Generic.List[string]
        $pureRustOk   = $true
        $inspectorOk  = $true

        if (-not $SkipNerdStats) {
            $scrollStress = Invoke-FourKScrollStress -VitroBin $ExePath

            Write-Host 'Running Nerd Suite: cargo bench -p vitro-decode --bench decode_bench...' -ForegroundColor Cyan
            $prevEap = $ErrorActionPreference
            $ErrorActionPreference = 'Continue'
            $benchOut = & cargo bench -p vitro-decode --bench decode_bench 2>&1
            $benchExit = $LASTEXITCODE
            $ErrorActionPreference = $prevEap
            if ($benchExit -ne 0) {
                Write-Warning "cargo bench exited with code $benchExit"
            }
            foreach ($line in $benchOut) {
                $s = "$line"
                if ($s -match '^\s*(decode_|probe_)' -or $s -match 'MP/s|ns/iter|us/iter|ms/iter') {
                    $decodeRows.Add($s.Trim())
                }
            }

            $prevEap = $ErrorActionPreference
            $ErrorActionPreference = 'Continue'
            $treeOut = & cargo tree --workspace --prefix none 2>$null
            $ErrorActionPreference = $prevEap
            $badDeps = $treeOut | Select-String -Pattern '^(cc|cmake|nasm-rs|vcpkg|pkg-config) '
            $pureRustOk = (-not [bool]$badDeps)
        }

        $hwInsp   = Get-Prop $vitroHw   'inspector_triggered'
        $warpInsp = Get-Prop $vitroWarp 'inspector_triggered'
        $inspectorOk = (-not [bool]$hwInsp) -and (-not [bool]$warpInsp)

        # 5. Evaluate overall status vs v0.1.0 baseline
        $hwLat    = Get-Prop $vitroHw   'latency'
        $hwRamObj = Get-Prop $vitroHw   'ram_mb'
        $warmLat  = Get-Prop $vitroWarm 'latency'
        $warmRamObj = Get-Prop $vitroWarm 'ram_mb'
        $warpLat  = Get-Prop $vitroWarp 'latency'
        $warpRamObj = Get-Prop $vitroWarp 'ram_mb'

        $hwP50    = Get-Prop $hwLat      'p50'
        $hwP95    = Get-Prop $hwLat      'p95'
        $hwRam    = Get-Prop $hwRamObj   'p50'
        $warmP50  = Get-Prop $warmLat    'p50'
        $warmP95  = Get-Prop $warmLat    'p95'
        $warmRam  = Get-Prop $warmRamObj 'p50'
        $warmIdle = Get-Prop $vitroWarm  'daemon_idle_mb'
        $warpP50  = Get-Prop $warpLat    'p50'
        $warpP95  = Get-Prop $warpLat    'p95'
        $warpRam  = Get-Prop $warpRamObj 'p50'

        $regressions = New-Object System.Collections.Generic.List[string]
        if ($sizeBytes -gt [int64](4.5 * 1MB)) { $regressions.Add('Binary > 4.5 MB gate') }
        if ($null -ne $warmP50 -and $warmP50 -gt ($Baseline.WarmP50Ms + 5.0))   { $regressions.Add("Warm IPC p50 ($warmP50 ms)") }
        if ($null -ne $warpP50 -and $warpP50 -gt ($Baseline.WarpP50Ms * 1.25)) { $regressions.Add("Cold WARP p50 ($warpP50 ms)") }
        if ($null -ne $hwP50   -and $hwP50   -gt ($Baseline.ColdHwP50Ms * 1.25)) { $regressions.Add("Cold HW p50 ($hwP50 ms)") }
        if (-not $pureRustOk)  { $regressions.Add('Non-Rust build dep') }
        if (-not $inspectorOk) { $regressions.Add('Inspector triggered on PNG') }

        $statusText = if ($regressions.Count -eq 0) {
            'PASS'
        } else {
            'CHECK (' + ($regressions -join '; ') + ')'
        }

        $scrollPeakSummary = '_skipped_'
        if ($null -ne $scrollStress -and $null -ne $scrollStress.mixed_res -and $null -ne $scrollStress.same_res) {
            $peakWs   = [math]::Max($scrollStress.mixed_res.ws_peak_mb, $scrollStress.same_res.ws_peak_mb)
            $peakPriv = [math]::Max($scrollStress.mixed_res.priv_peak_mb, $scrollStress.same_res.priv_peak_mb)
            $scrollPeakSummary = "``{0} / {1} MB``" -f $peakWs.ToString('F1', [System.Globalization.CultureInfo]::InvariantCulture), $peakPriv.ToString('F1', [System.Globalization.CultureInfo]::InvariantCulture)
        }

        $envInfo   = $hwData.environment
        $osName    = Get-Prop $envInfo 'os_name'
        $cpuName   = Get-Prop $envInfo 'cpu'
        $gpuName   = Get-Prop $envInfo 'gpu'
        $refreshHz = Get-Prop $envInfo 'refresh_hz'
        $imgName   = Get-Prop $envInfo 'image_name'
        $imgDims   = Get-Prop $envInfo 'image_dims'
        $imgSizeMb = Get-Prop $envInfo 'image_size_mb'

        $overviewRow = "| $dateStr | ``v$version`` (``$shaLabel``) — $Label | ``$(Format-Num $sizeMb 'MB')`` | ``$(Format-Num $warmP50 'ms')`` | ``$(Format-Num $warpP50 'ms')`` | ``$(Format-Num $hwP50 'ms')`` | $scrollPeakSummary | **$statusText** |"

        # 6. Build detailed Markdown entry
        $md = New-Object System.Collections.Generic.List[string]
        $md.Add("### $dateStr — ``v$version`` (``$shaLabel`` on ``$gitBranch``) — $Label")
        $md.Add('')
        $md.Add("- **Host:** $osName · $cpuName · $gpuName$(if ($refreshHz) { " @ $refreshHz Hz" })")
        $md.Add("- **Test Image:** ``$imgName`` ($imgDims, $imgSizeMb MB) · **Iterations:** ``$ColdRuns`` cold HW / ``$WarmRuns`` warm IPC / ``$WarpRuns`` cold WARP")
        $md.Add("- **Binary Size:** **``$(Format-Num $sizeMb 'MB')``** (``$sizeBytes`` bytes; goal ``<= 4.0 MB``, gate ``<= 4.5 MB``) · **Status:** **$statusText**")
        $md.Add('')
        $md.Add('#### Delta vs `v0.1.0` Baseline')
        $md.Add('')
        $md.Add('| Metric | `v0.1.0` Baseline | This Build | Delta vs `v0.1.0` |')
        $md.Add('|---|---:|---:|---|')
        $md.Add("| Binary Size | ``2.34 MB`` | ``$(Format-Num $sizeMb 'MB')`` | $(Format-Delta $sizeMb $Baseline.SizeMb 'MB' 25.0 0.5) |")
        $md.Add("| Warm Standby IPC p50 | ``1.53 ms`` | ``$(Format-Num $warmP50 'ms')`` | $(Format-Delta $warmP50 $Baseline.WarmP50Ms 'ms' 25.0 1.0) |")
        $md.Add("| Cold Start (WARP) p50 | ``33.27 ms`` | ``$(Format-Num $warpP50 'ms')`` | $(Format-Delta $warpP50 $Baseline.WarpP50Ms 'ms' 15.0 5.0) |")
        $md.Add("| Cold Start (HW D3D11) p50 | ``86.08 ms`` | ``$(Format-Num $hwP50 'ms')`` | $(Format-Delta $hwP50 $Baseline.ColdHwP50Ms 'ms' 15.0 10.0) |")
        $md.Add("| Cold Start (HW D3D11) RAM p50 | ``70.41 MB`` | ``$(Format-Num $hwRam 'MB')`` | $(Format-Delta $hwRam $Baseline.ColdHwRamMb 'MB' 20.0 15.0) |")
        $md.Add('')

        $md.Add('#### Startup Race & Competitor Comparison')
        $md.Add('')
        $md.Add('| Viewer | Mode | Binary (MB) | First Pixel / Window p50 (ms) | p95 (ms) | Working-Set RAM p50 (MB) | Measurement Method |')
        $md.Add('|---|---|---:|---:|---:|---:|---|')
        if ($null -ne $vitroWarm) {
            $ramStr = Format-Num $warmRam
            if ($null -ne $warmIdle) { $ramStr = "$ramStr *($(Format-Num $warmIdle) idle)*" }
            $md.Add("| **Vitro** | Warm Standby (``--daemon`` IPC) | **$(Format-Num $sizeMb)** | **$(Format-Num $warmP50)** | $(Format-Num $warmP95) | $ramStr | $($vitroWarm.method) |")
        }
        if ($null -ne $vitroWarp) {
            $md.Add("| **Vitro** | Cold Start (D3D11 WARP) | **$(Format-Num $sizeMb)** | **$(Format-Num $warpP50)** | $(Format-Num $warpP95) | $(Format-Num $warpRam) | $($vitroWarp.method) |")
        }
        if ($null -ne $vitroHw) {
            $md.Add("| **Vitro** | Cold Start (HW D3D11) | **$(Format-Num $sizeMb)** | **$(Format-Num $hwP50)** | $(Format-Num $hwP95) | $(Format-Num $hwRam) | $($vitroHw.method) |")
        }
        foreach ($c in $competitors) {
            $cBinVal = Get-Prop $c 'binary_mb'
            $cLat    = Get-Prop $c 'latency'
            $cRamObj = Get-Prop $c 'ram_mb'
            $cBin = if ($null -ne $cBinVal) { Format-Num $cBinVal } else { 'N/A' }
            $cP50 = if ($cLat)    { Format-Num (Get-Prop $cLat 'p50') }    else { 'N/A' }
            $cP95 = if ($cLat)    { Format-Num (Get-Prop $cLat 'p95') }    else { 'N/A' }
            $cRam = if ($cRamObj) { Format-Num (Get-Prop $cRamObj 'p50') } else { 'N/A' }
            $md.Add("| **$(Get-Prop $c 'viewer')** | $(Get-Prop $c 'mode') | $cBin | $cP50 | $cP95 | $cRam | $(Get-Prop $c 'method') |")
        }
        $md.Add('')

        # Collapsible "For Nerds" deep section
        $md.Add('<details>')
        $md.Add("<summary>For Nerds — QPC Phase Breakdown, 4K Scroll RAM Stress &amp; Decode Microbenchmarks (v$version / $shaLabel)</summary>")
        $md.Add('')

        $md.Add('#### Cold-Start QPC Phase Breakdown (`bench_4k.png`)')
        $md.Add('')
        $md.Add('| Phase | Milestone | HW D3D11 p50 / p95 / Min (ms) | WARP p50 / p95 / Min (ms) |')
        $md.Add('|---|---|---:|---:|')
        $phaseRows = @(
            @('t1', 't1_window_dwm_ms',  'CreateWindowExW + DWM ready'),
            @('t2', 't2_d3d11_dcomp_ms', 'D3D11CreateDevice + DirectComposition swapchain'),
            @('t3', 't3_decode_ms',      'File mmap + SIMD decode finished'),
            @('t4', 't4_first_pixel_ms', 'GPU upload + first Present (**First Pixel**)'),
            @('t5', 't5_phase1_hud_ms',  'Async Phase 1 HUD + StrCmpLogicalW folder scan')
        )
        $hwPhases   = Get-Prop $vitroHw   'phases'
        $warpPhases = Get-Prop $vitroWarp 'phases'
        foreach ($pr in $phaseRows) {
            $tag = $pr[0]
            $key = $pr[1]
            $hwPh   = Get-Prop $hwPhases   $key
            $warpPh = Get-Prop $warpPhases $key
            $hwP50Ph   = Get-Prop $hwPh   'p50'
            $warpP50Ph = Get-Prop $warpPh 'p50'
            $hwTxt   = if ($null -ne $hwP50Ph)   { "``$(Format-Num $hwP50Ph) / $(Format-Num (Get-Prop $hwPh 'p95')) / $(Format-Num (Get-Prop $hwPh 'min'))``" }     else { 'N/A' }
            $warpTxt = if ($null -ne $warpP50Ph) { "``$(Format-Num $warpP50Ph) / $(Format-Num (Get-Prop $warpPh 'p95')) / $(Format-Num (Get-Prop $warpPh 'min'))``" } else { 'N/A' }
            $md.Add("| ``$tag`` | $($pr[2]) | $hwTxt | $warpTxt |")
        }
        $inspLabel = if ($inspectorOk) { '``0.00`` *(not triggered)*' } else { '**TRIGGERED (REGRESSION)**' }
        $md.Add("| ``p2`` | Lazy Option 2 GPU Inspector cost (unopened) | $inspLabel | $inspLabel |")
        $md.Add('')

        if ($null -ne $scrollStress) {
            $md.Add('#### 4K Rapid-Scroll RAM & Rapid-Click Stress Test (30 scrolls across 22 × 4K PNGs = ~730 MB RGBA8)')
            $md.Add('')
            $md.Add('| Workload | Working Set Avg / Peak / Idle | Private Bytes Avg / Peak / Idle | Notes |')
            $md.Add('|---|---:|---:|---|')
            if ($scrollStress.mixed_res) {
                $m = $scrollStress.mixed_res
                $md.Add("| Mixed-Res 4K (realloc + Trim) | ``$($m.ws_avg_mb) / $($m.ws_peak_mb) / $($m.ws_idle_mb) MB`` | ``$($m.priv_avg_mb) / $($m.priv_peak_mb) / $($m.priv_idle_mb) MB`` | Final: ``$($m.final_title)`` |")
            }
            if ($scrollStress.same_res) {
                $s = $scrollStress.same_res
                $dcStr = if ($s.dbl_click_ok) { '6/6 rapid clicks+dblclicks PASS' } else { "dblclick check: $($s.final_title)" }
                $md.Add("| Same-Res 4K (in-place reuse) | ``$($s.ws_avg_mb) / $($s.ws_peak_mb) / $($s.ws_idle_mb) MB`` | ``$($s.priv_avg_mb) / $($s.priv_peak_mb) / $($s.priv_idle_mb) MB`` | $dcStr |")
            }
            $md.Add('')
        }

        if ($decodeRows.Count -gt 0) {
            $md.Add('#### Decode Microbenchmarks (`cargo bench -p vitro-decode --bench decode_bench`)')
            $md.Add('')
            $md.Add('```text')
            foreach ($r in $decodeRows) { $md.Add($r) }
            $md.Add('```')
            $md.Add('')
        }

        $md.Add('#### Hard Invariant Checks')
        $md.Add('')
        $md.Add("- **Pure-Rust build (0 C/C++/CMake/NASM/vcpkg deps):** $(if ($pureRustOk) { 'PASS' } else { 'FAIL' })")
        $md.Add("- **Zero Phase 2 Inspector cost on PNG (``inspector_triggered == false``):** $(if ($inspectorOk) { 'PASS' } else { 'FAIL' })")
        $md.Add("- **Binary size gate (``<= 4.0 MB`` target / ``<= 4.5 MB`` hard gate):** $(Format-Num $sizeMb 'MB') ($sizeBytes bytes)")
        $md.Add('')
        $md.Add('</details>')
        $md.Add('')

        $entryText = ($md -join "`n")

        if ($NoWriteLog) {
            Write-Output $overviewRow
            Write-Output ''
            Write-Output $entryText
        } else {
            if (-not (Test-Path $LogPath)) {
                throw "PERF_LOG.md not found at $LogPath"
            }
            $existing = [System.IO.File]::ReadAllText($LogPath, $utf8NoBom)
            $overviewMarker = '<!-- PERF_OVERVIEW_ROWS -->'
            $entriesMarker  = '<!-- PERF_LOG_ENTRIES -->'
            if (-not $existing.Contains($overviewMarker) -or -not $existing.Contains($entriesMarker)) {
                throw "PERF_LOG.md is missing required insertion markers ($overviewMarker / $entriesMarker)"
            }
            $updated = $existing.Replace($overviewMarker, "$overviewMarker`n$overviewRow")
            $updated = $updated.Replace($entriesMarker, "$entriesMarker`n`n$entryText")
            [System.IO.File]::WriteAllText($LogPath, $updated, $utf8NoBom)
            Write-Host "Appended performance log entry to $LogPath" -ForegroundColor Green
            Write-Output $overviewRow
        }
    } finally {
        Remove-Item -Recurse -Force $tmpRunDir -ErrorAction SilentlyContinue
    }
} finally {
    Pop-Location
}
