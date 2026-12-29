#Requires -Version 5.1
<#
.SYNOPSIS
    Reproducible cold-start, warm-standby IPC, RAM, and binary-size benchmark harness for Vitro.

.DESCRIPTION
    Measures Vitro's Phase 0..1 startup timings via built-in QPC `--trace-startup --trace-json --trace-exit`
    telemetry, opt-in Warm Standby IPC latency (`--daemon --trace-json`) and idle RAM, kernel-recorded
    peak/active working-set memory footprint, and binary size, then compares against any installed Windows
    image viewers detected on the host (Windows Photos, IrfanView, ImageGlass, Oculante).

    Outputs clean, publication-ready Markdown tables to stdout and optionally saves Markdown
    and raw JSON telemetry files.

.PARAMETER VitroExe
    Path to the compiled release vitro.exe binary. Defaults to ..\target\release\vitro.exe.

.PARAMETER ImagePath
    Path to the benchmark image. If omitted, uses benches\fixtures\bench_4k.png (generating a
    deterministic synthetic 3840x2160 PNG automatically if absent).

.PARAMETER ColdRuns
    Number of cold-start iterations per viewer (default: 10; use 20 for publication runs).

.PARAMETER WarmRuns
    Number of warm-standby IPC iterations for Vitro (default: 10; set 0 to skip).

.PARAMETER TimeoutMs
    Maximum wait per launch iteration in milliseconds (default: 10000).

.PARAMETER CoolDownMs
    Cooldown delay between iterations in milliseconds (default: 250).

.PARAMETER ForceWarp
    Pass `--warp` to Vitro cold runs (forces D3D11 WARP software rendering for headless CI runners).

.PARAMETER SkipCompetitors
    Skip benchmarking other installed viewers on the host.

.PARAMETER SkipVitro
    Skip benchmarking Vitro (competitors only).

.PARAMETER OutputMarkdown
    Optional path to write the generated Markdown benchmark report.

.PARAMETER OutputJson
    Optional path to write raw structured JSON measurements.

.PARAMETER ShowStandbyPurgeNotes
    Print instructions for purging the Windows Standby List between cold runs.

.EXAMPLE
    .\benches\startup_race.ps1

.EXAMPLE
    .\benches\startup_race.ps1 -ColdRuns 20 -WarmRuns 20 -OutputMarkdown benches\results\race.md -OutputJson benches\results\race.json
#>
[CmdletBinding()]
param(
    [string]$VitroExe = '',
    [string]$ImagePath = '',
    [ValidateRange(1, 200)]
    [int]$ColdRuns = 10,
    [ValidateRange(0, 200)]
    [int]$WarmRuns = 10,
    [ValidateRange(1000, 60000)]
    [int]$TimeoutMs = 10000,
    [ValidateRange(0, 5000)]
    [int]$CoolDownMs = 250,
    [switch]$ForceWarp,
    [switch]$SkipCompetitors,
    [switch]$SkipVitro,
    [string]$OutputMarkdown = '',
    [string]$OutputJson = '',
    [switch]$ShowStandbyPurgeNotes
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$RepoRoot  = Split-Path -Parent $ScriptDir

if ([string]::IsNullOrWhiteSpace($VitroExe)) {
    $VitroExe = Join-Path $RepoRoot 'target\release\vitro.exe'
}

# ---------------------------------------------------------------------------
# Native Win32 / DWM / COM / Process Memory / Fast Fixture Helper (PS 5.1 & 7+ safe)
# ---------------------------------------------------------------------------
if (-not ('VitroBench.Win32Probe' -as [type])) {
    Add-Type -ReferencedAssemblies @('System.Drawing') -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Drawing;
using System.Drawing.Imaging;
using System.IO;
using System.Runtime.InteropServices;

namespace VitroBench
{
    public static class Win32Probe
    {
        private const int DWMWA_CLOAKED = 14;
        private const uint WM_CLOSE = 0x0010;

        private delegate bool EnumWindowsProc(IntPtr hWnd, IntPtr lParam);

        [StructLayout(LayoutKind.Sequential)]
        private struct RECT
        {
            public int Left;
            public int Top;
            public int Right;
            public int Bottom;
        }

        [StructLayout(LayoutKind.Sequential)]
        private struct PROCESS_MEMORY_COUNTERS
        {
            public uint cb;
            public uint PageFaultCount;
            public UIntPtr PeakWorkingSetSize;
            public UIntPtr WorkingSetSize;
            public UIntPtr QuotaPeakPagedPoolUsage;
            public UIntPtr QuotaPagedPoolUsage;
            public UIntPtr QuotaPeakNonPagedPoolUsage;
            public UIntPtr QuotaNonPagedPoolUsage;
            public UIntPtr PagefileUsage;
            public UIntPtr PeakPagefileUsage;
        }

        [DllImport("user32.dll")]
        private static extern bool EnumWindows(EnumWindowsProc lpEnumFunc, IntPtr lParam);

        [DllImport("user32.dll")]
        private static extern bool IsWindowVisible(IntPtr hWnd);

        [DllImport("user32.dll")]
        private static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint lpdwProcessId);

        [DllImport("user32.dll")]
        private static extern bool GetWindowRect(IntPtr hWnd, out RECT lpRect);

        [DllImport("user32.dll", SetLastError = true)]
        private static extern bool PostMessage(IntPtr hWnd, uint Msg, IntPtr wParam, IntPtr lParam);

        [DllImport("dwmapi.dll")]
        private static extern int DwmGetWindowAttribute(IntPtr hwnd, int dwAttribute, out int pvAttribute, int cbAttribute);

        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern bool K32GetProcessMemoryInfo(IntPtr hProcess, out PROCESS_MEMORY_COUNTERS counters, uint cb);

        // Works even after the process has exited, as long as the OS process handle is still open.
        public static long GetPeakWorkingSetBytes(IntPtr processHandle)
        {
            if (processHandle == IntPtr.Zero)
            {
                return -1;
            }
            PROCESS_MEMORY_COUNTERS pmc;
            pmc.cb = (uint)Marshal.SizeOf(typeof(PROCESS_MEMORY_COUNTERS));
            if (K32GetProcessMemoryInfo(processHandle, out pmc, pmc.cb))
            {
                return (long)pmc.PeakWorkingSetSize.ToUInt64();
            }
            return -1;
        }

        public static IntPtr FindVisibleWindow(int[] processIds)
        {
            if (processIds == null || processIds.Length == 0)
            {
                return IntPtr.Zero;
            }

            var pidSet = new HashSet<uint>();
            for (int i = 0; i < processIds.Length; i++)
            {
                if (processIds[i] > 0)
                {
                    pidSet.Add((uint)processIds[i]);
                }
            }

            IntPtr found = IntPtr.Zero;
            EnumWindows((hWnd, lParam) =>
            {
                uint pid;
                GetWindowThreadProcessId(hWnd, out pid);
                if (!pidSet.Contains(pid))
                {
                    return true;
                }

                if (!IsWindowVisible(hWnd))
                {
                    return true;
                }

                int cloaked = 0;
                int hr = DwmGetWindowAttribute(hWnd, DWMWA_CLOAKED, out cloaked, Marshal.SizeOf(typeof(int)));
                if (hr == 0 && cloaked != 0)
                {
                    return true;
                }

                RECT rect;
                if (GetWindowRect(hWnd, out rect))
                {
                    int width = rect.Right - rect.Left;
                    int height = rect.Bottom - rect.Top;
                    if (width >= 64 && height >= 64)
                    {
                        found = hWnd;
                        return false;
                    }
                }

                return true;
            }, IntPtr.Zero);

            return found;
        }

        public static bool SendClose(IntPtr hWnd)
        {
            if (hWnd == IntPtr.Zero)
            {
                return false;
            }
            return PostMessage(hWnd, WM_CLOSE, IntPtr.Zero, IntPtr.Zero);
        }

        // COM interop for launching MSIX/UWP apps (e.g. Windows Photos) with a specific file
        [ComImport, Guid("43826d1e-e718-42ee-bc55-a1e261c37bfe"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
        private interface IShellItem { }

        [ComImport, Guid("b63ea76d-1f85-456f-a19c-48159efa858b"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
        private interface IShellItemArray { }

        [ComImport, Guid("2e941141-7f97-4756-ba1d-9decde894a3d"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
        private interface IApplicationActivationManager
        {
            [PreserveSig]
            int ActivateApplication(
                [In, MarshalAs(UnmanagedType.LPWStr)] string appUserModelId,
                [In, MarshalAs(UnmanagedType.LPWStr)] string arguments,
                [In] uint options,
                out uint processId);

            [PreserveSig]
            int ActivateForFile(
                [In, MarshalAs(UnmanagedType.LPWStr)] string appUserModelId,
                [In] IShellItemArray itemArray,
                [In, MarshalAs(UnmanagedType.LPWStr)] string verb,
                out uint processId);
        }

        [ComImport, Guid("45BA127D-10A8-46EA-8AB7-56EA9078943C")]
        private class ApplicationActivationManager { }

        [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
        private struct SHELLEXECUTEINFO
        {
            public int cbSize;
            public uint fMask;
            public IntPtr hwnd;
            public string lpVerb;
            public string lpFile;
            public string lpParameters;
            public string lpDirectory;
            public int nShow;
            public IntPtr hInstApp;
            public IntPtr lpIDList;
            public string lpClass;
            public IntPtr hkeyClass;
            public uint dwHotKey;
            public IntPtr hIconOrMonitor;
            public IntPtr hProcess;
        }

        [DllImport("shell32.dll", CharSet = CharSet.Unicode)]
        private static extern int SHCreateItemFromParsingName(
            [MarshalAs(UnmanagedType.LPWStr)] string pszPath,
            IntPtr pbc,
            [In] ref Guid riid,
            [MarshalAs(UnmanagedType.Interface)] out IShellItem ppv);

        [DllImport("shell32.dll")]
        private static extern int SHCreateShellItemArrayFromShellItem(
            IShellItem psi,
            [In] ref Guid riid,
            [MarshalAs(UnmanagedType.Interface)] out IShellItemArray ppv);

        [DllImport("shell32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        private static extern bool ShellExecuteEx(ref SHELLEXECUTEINFO lpExecInfo);

        [DllImport("kernel32.dll")]
        private static extern uint GetProcessId(IntPtr handle);

        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern bool CloseHandle(IntPtr hObject);

        public static int LaunchViaProgId(string progId, string filePath)
        {
            var sei = new SHELLEXECUTEINFO();
            sei.cbSize = Marshal.SizeOf(typeof(SHELLEXECUTEINFO));
            // SEE_MASK_CLASSNAME (0x1) | SEE_MASK_NOCLOSEPROCESS (0x40) | SEE_MASK_FLAG_NO_UI (0x400)
            sei.fMask = 0x00000001u | 0x00000040u | 0x00000400u;
            sei.lpVerb = "open";
            sei.lpFile = filePath;
            sei.lpClass = progId;
            sei.nShow = 1; // SW_SHOWNORMAL

            if (!ShellExecuteEx(ref sei))
            {
                int err = Marshal.GetLastWin32Error();
                throw new System.ComponentModel.Win32Exception(err, "ShellExecuteEx failed for ProgId " + progId);
            }

            int pid = 0;
            if (sei.hProcess != IntPtr.Zero)
            {
                try
                {
                    pid = (int)GetProcessId(sei.hProcess);
                }
                finally
                {
                    CloseHandle(sei.hProcess);
                }
            }
            return pid;
        }

        public static int ActivateAppForFile(string appUserModelId, string filePath)
        {
            Guid shellItemGuid = new Guid("43826d1e-e718-42ee-bc55-a1e261c37bfe");
            Guid shellArrayGuid = new Guid("b63ea76d-1f85-456f-a19c-48159efa858b");

            IShellItem item;
            int hr = SHCreateItemFromParsingName(filePath, IntPtr.Zero, ref shellItemGuid, out item);
            if (hr != 0)
            {
                Marshal.ThrowExceptionForHR(hr);
            }

            IShellItemArray itemArray;
            hr = SHCreateShellItemArrayFromShellItem(item, ref shellArrayGuid, out itemArray);
            if (hr != 0)
            {
                Marshal.ThrowExceptionForHR(hr);
            }

            var manager = (IApplicationActivationManager)new ApplicationActivationManager();
            uint pid;
            hr = manager.ActivateForFile(appUserModelId, itemArray, "open", out pid);
            if (hr != 0)
            {
                Marshal.ThrowExceptionForHR(hr);
            }
            return (int)pid;
        }

        // Fast deterministic 4K PNG generator (LockBits + xorshift32 micro-grain)
        public static void GenerateSynthetic4KPng(string outputPath, int width, int height)
        {
            string dir = Path.GetDirectoryName(outputPath);
            if (!string.IsNullOrEmpty(dir) && !Directory.Exists(dir))
            {
                Directory.CreateDirectory(dir);
            }

            using (var bmp = new Bitmap(width, height, PixelFormat.Format24bppRgb))
            {
                var rect = new Rectangle(0, 0, width, height);
                BitmapData data = bmp.LockBits(rect, ImageLockMode.WriteOnly, PixelFormat.Format24bppRgb);
                try
                {
                    int stride = data.Stride;
                    byte[] row = new byte[stride];
                    uint state = 0x56495452u; // "VITR"

                    for (int y = 0; y < height; y++)
                    {
                        int gy = (y * 255) / (height - 1);
                        for (int x = 0; x < width; x++)
                        {
                            // Deterministic xorshift32 for realistic photographic PNG entropy
                            state ^= state << 13;
                            state ^= state >> 17;
                            state ^= state << 5;
                            int grain = (int)(state & 0x1Fu) - 16;

                            int gx = (x * 255) / (width - 1);
                            int wave = ((x ^ y) >> 3) & 0x3F;

                            int r = ClampByte((gx * 3 + wave) / 4 + grain);
                            int g = ClampByte((gy * 3 + (255 - gx)) / 4 + (grain >> 1));
                            int b = ClampByte(((255 - gy) * 2 + gx + wave) / 4 - grain);

                            int idx = x * 3;
                            row[idx]     = (byte)b;
                            row[idx + 1] = (byte)g;
                            row[idx + 2] = (byte)r;
                        }
                        Marshal.Copy(row, 0, IntPtr.Add(data.Scan0, y * stride), stride);
                    }
                }
                finally
                {
                    bmp.UnlockBits(data);
                }

                bmp.Save(outputPath, ImageFormat.Png);
            }
        }

        private static int ClampByte(int v)
        {
            if (v < 0) return 0;
            if (v > 255) return 255;
            return v;
        }
    }
}
'@
}

# ---------------------------------------------------------------------------
# Statistics & Utility Functions
# ---------------------------------------------------------------------------
function Get-Percentile {
    param(
        [double[]]$Values,
        [double]$Percentile
    )
    if ($null -eq $Values -or $Values.Count -eq 0) {
        return $null
    }
    $sorted = @($Values | Sort-Object)
    if ($sorted.Count -eq 1) {
        return [double]$sorted[0]
    }
    $rank = ($Percentile / 100.0) * ($sorted.Count - 1)
    $low  = [int][math]::Floor($rank)
    $high = [int][math]::Ceiling($rank)
    if ($low -eq $high) {
        return [double]$sorted[$low]
    }
    $frac = $rank - $low
    return [double]($sorted[$low] + ($sorted[$high] - $sorted[$low]) * $frac)
}

function Get-StatsSummary {
    param([double[]]$Values)
    if ($null -eq $Values -or $Values.Count -eq 0) {
        return $null
    }
    $sorted = @($Values | Sort-Object)
    $sum = 0.0
    foreach ($v in $sorted) { $sum += $v }
    return [ordered]@{
        count = $sorted.Count
        min   = [math]::Round($sorted[0], 2)
        p50   = [math]::Round((Get-Percentile -Values $sorted -Percentile 50), 2)
        p95   = [math]::Round((Get-Percentile -Values $sorted -Percentile 95), 2)
        max   = [math]::Round($sorted[$sorted.Count - 1], 2)
        mean  = [math]::Round($sum / $sorted.Count, 2)
    }
}

function Format-Metric {
    param(
        [object]$Value,
        [string]$Suffix = ''
    )
    if ($null -eq $Value) {
        return 'N/A'
    }
    return ('{0:N2}{1}' -f [double]$Value, $Suffix)
}

function Resolve-BenchmarkImage {
    param([string]$RequestedPath)
    if (-not [string]::IsNullOrWhiteSpace($RequestedPath)) {
        if (-not (Test-Path $RequestedPath)) {
            throw "Requested image does not exist: $RequestedPath"
        }
        return (Resolve-Path $RequestedPath).Path
    }

    $fixturesDir = Join-Path $ScriptDir 'fixtures'
    $defaultPng  = Join-Path $fixturesDir 'bench_4k.png'
    if (Test-Path $defaultPng) {
        return (Resolve-Path $defaultPng).Path
    }

    Write-Host "Generating deterministic 3840x2160 synthetic benchmark PNG at $defaultPng ..." -ForegroundColor Cyan
    [VitroBench.Win32Probe]::GenerateSynthetic4KPng($defaultPng, 3840, 2160)
    return (Resolve-Path $defaultPng).Path
}

function Get-HostEnvironmentInfo {
    param([string]$ImgPath)

    $os = Get-CimInstance -ClassName Win32_OperatingSystem -ErrorAction SilentlyContinue
    $cpu = Get-CimInstance -ClassName Win32_Processor -ErrorAction SilentlyContinue | Select-Object -First 1
    $gpus = @(Get-CimInstance -ClassName Win32_VideoController -ErrorAction SilentlyContinue |
        Where-Object { $_.Name -notmatch 'Basic Display' })
    if ($gpus.Count -eq 0) {
        $gpus = @(Get-CimInstance -ClassName Win32_VideoController -ErrorAction SilentlyContinue)
    }
    $primaryGpu = $gpus | Select-Object -First 1

    $imgInfo = Get-Item $ImgPath
    $dims = 'Unknown'
    try {
        $imgObj = [System.Drawing.Image]::FromFile($ImgPath)
        try {
            $dims = "$($imgObj.Width)x$($imgObj.Height)"
        } finally {
            $imgObj.Dispose()
        }
    } catch {
        $dims = 'Unknown'
    }

    return [ordered]@{
        timestamp_utc   = (Get-Date).ToUniversalTime().ToString('o')
        os_name         = if ($os) { "$($os.Caption) (Build $($os.BuildNumber))" } else { [Environment]::OSVersion.VersionString }
        cpu             = if ($cpu) { $cpu.Name.Trim() } else { 'Unknown' }
        gpu             = if ($primaryGpu) { $primaryGpu.Name.Trim() } else { 'Unknown' }
        refresh_hz      = if ($primaryGpu -and $primaryGpu.CurrentRefreshRate) { [int]$primaryGpu.CurrentRefreshRate } else { $null }
        image_name      = $imgInfo.Name
        image_dims      = $dims
        image_size_mb   = [math]::Round($imgInfo.Length / 1MB, 2)
        powershell      = $PSVersionTable.PSVersion.ToString()
    }
}

function Get-ProcessTreeWorkingSetMb {
    param(
        [int[]]$ProcessIds,
        [string[]]$ProcessNames = @()
    )
    $seen = @{}
    $totalBytes = [int64]0

    foreach ($p in $ProcessIds) {
        if ($p -gt 0 -and -not $seen.ContainsKey($p)) {
            $proc = Get-Process -Id $p -ErrorAction SilentlyContinue
            if ($proc) {
                $seen[$p] = $true
                try { $totalBytes += [int64]$proc.WorkingSet64 } catch {}
            }
        }
    }

    foreach ($name in $ProcessNames) {
        if ([string]::IsNullOrWhiteSpace($name)) { continue }
        $procs = Get-Process -Name $name -ErrorAction SilentlyContinue
        foreach ($proc in $procs) {
            if (-not $seen.ContainsKey($proc.Id)) {
                $seen[$proc.Id] = $true
                try { $totalBytes += [int64]$proc.WorkingSet64 } catch {}
            }
        }
    }

    if ($totalBytes -le 0) {
        return $null
    }
    return [math]::Round($totalBytes / 1MB, 2)
}

function Stop-ProcessesCleanly {
    param(
        [System.Diagnostics.Process]$Process,
        [IntPtr]$WindowHandle = [IntPtr]::Zero,
        [string[]]$ExtraNames = @()
    )
    if ($WindowHandle -ne [IntPtr]::Zero) {
        [void][VitroBench.Win32Probe]::SendClose($WindowHandle)
    } elseif ($Process -and -not $Process.HasExited) {
        try { [void]$Process.CloseMainWindow() } catch {}
    }

    if ($Process -and -not $Process.HasExited) {
        if (-not $Process.WaitForExit(1500)) {
            try { $Process.Kill() } catch {}
            try { [void]$Process.WaitForExit(1000) } catch {}
        }
    }

    foreach ($name in $ExtraNames) {
        $extras = Get-Process -Name $name -ErrorAction SilentlyContinue
        foreach ($p in $extras) {
            try { [void]$p.CloseMainWindow() } catch {}
            if (-not $p.WaitForExit(800)) {
                try { $p.Kill() } catch {}
            }
        }
    }
}

# ---------------------------------------------------------------------------
# Parser for `vitro-trace` `StartupReport::to_json()` (Shape A + Shape B)
# ---------------------------------------------------------------------------
function ConvertFrom-StartupTraceOutput {
    param([string]$CombinedText)
    if ([string]::IsNullOrWhiteSpace($CombinedText)) {
        return $null
    }

    $parsed = $null
    $trimmed = $CombinedText.Trim()
    try {
        $parsed = $trimmed | ConvertFrom-Json
    } catch {
        $lines = $trimmed -split "`r?`n"
        for ($i = $lines.Count - 1; $i -ge 0; $i--) {
            $line = $lines[$i].Trim()
            if ($line.StartsWith('{') -and $line.EndsWith('}')) {
                try {
                    $parsed = $line | ConvertFrom-Json
                    break
                } catch {}
            }
        }
        if ($null -eq $parsed) {
            $firstBrace = $trimmed.IndexOf('{')
            $lastBrace  = $trimmed.LastIndexOf('}')
            if ($firstBrace -ge 0 -and $lastBrace -gt $firstBrace) {
                $candidate = $trimmed.Substring($firstBrace, $lastBrace - $firstBrace + 1)
                try {
                    $parsed = $candidate | ConvertFrom-Json
                } catch {}
            }
        }
    }

    if ($null -eq $parsed) {
        return $null
    }

    $phases = [ordered]@{
        t0_ms               = $null
        t1_ms               = $null
        t2_ms               = $null
        t3_ms               = $null
        t4_ms               = $null
        t5_ms               = $null
        inspector_triggered = $false
        inspector_init_ms   = $null
    }

    if ($parsed.PSObject.Properties.Name -contains 'inspector_triggered' -and $null -ne $parsed.inspector_triggered) {
        $phases.inspector_triggered = [bool]$parsed.inspector_triggered
    }
    if ($parsed.PSObject.Properties.Name -contains 'inspector_init_ms' -and $null -ne $parsed.inspector_init_ms) {
        $phases.inspector_init_ms = [double]$parsed.inspector_init_ms
    }

    function Set-PhaseByName {
        param([string]$Key, [double]$ValueMs)
        $k = $Key.ToLowerInvariant()
        if ($k -match '^t0|main_entry|^main$')                  { $phases.t0_ms = $ValueMs; return }
        if ($k -match '^t1|window|dwm|create_window')           { $phases.t1_ms = $ValueMs; return }
        if ($k -match '^t2|d3d11|swapchain|dcomp|gpu')          { $phases.t2_ms = $ValueMs; return }
        if ($k -match '^t3|decode|mmap')                        { $phases.t3_ms = $ValueMs; return }
        if ($k -match '^t4|first_pixel|first_present|present')  { $phases.t4_ms = $ValueMs; return }
        if ($k -match '^t5|phase1|hud|folder')                  { $phases.t5_ms = $ValueMs; return }
        if ($k -match '^inspector_init')                        { $phases.inspector_init_ms = $ValueMs; $phases.inspector_triggered = $true; return }
    }

    # Shape A: array under .phases or .events (`vitro-trace` emits [{"phase":"t0_main_entry","elapsed_us":...,"elapsed_ms":...}])
    $phaseList = $null
    if ($parsed.PSObject.Properties.Name -contains 'phases' -and ($parsed.phases -is [System.Collections.IEnumerable]) -and -not ($parsed.phases -is [string])) {
        $phaseList = $parsed.phases
    } elseif ($parsed.PSObject.Properties.Name -contains 'events' -and ($parsed.events -is [System.Collections.IEnumerable]) -and -not ($parsed.events -is [string])) {
        $phaseList = $parsed.events
    }

    if ($null -ne $phaseList) {
        foreach ($entry in $phaseList) {
            if ($null -eq $entry) { continue }
            $props = $entry.PSObject.Properties.Name
            $label = $null
            foreach ($cand in @('phase', 'id', 'name', 'label', 'stage')) {
                if ($props -contains $cand -and -not [string]::IsNullOrWhiteSpace([string]$entry.$cand)) {
                    $label = [string]$entry.$cand
                    break
                }
            }
            if ($null -eq $label) { continue }

            $msVal = $null
            if ($props -contains 'elapsed_ms' -and $null -ne $entry.elapsed_ms)     { $msVal = [double]$entry.elapsed_ms }
            elseif ($props -contains 'ms' -and $null -ne $entry.ms)                 { $msVal = [double]$entry.ms }
            elseif ($props -contains 'offset_ms' -and $null -ne $entry.offset_ms)   { $msVal = [double]$entry.offset_ms }
            elseif ($props -contains 'elapsed_us' -and $null -ne $entry.elapsed_us) { $msVal = [double]$entry.elapsed_us / 1000.0 }
            elseif ($props -contains 'us' -and $null -ne $entry.us)                 { $msVal = [double]$entry.us / 1000.0 }
            elseif ($props -contains 'offset_us' -and $null -ne $entry.offset_us)   { $msVal = [double]$entry.offset_us / 1000.0 }

            if ($null -ne $msVal) {
                Set-PhaseByName -Key $label -ValueMs $msVal
            }
        }
    }

    # Shape B: flat top-level keys (`t0_ms`, `t1_window_ms`, `t2_gpu_ms`, `t3_decode_ms`, `t4_first_pixel_ms`, `t5_phase1_ms`)
    $containers = @($parsed)
    if ($parsed.PSObject.Properties.Name -contains 'phases' -and $parsed.phases -is [pscustomobject]) {
        $containers += $parsed.phases
    }

    foreach ($obj in $containers) {
        foreach ($prop in $obj.PSObject.Properties) {
            if ($null -eq $prop.Value) { continue }
            if (-not ($prop.Value -is [int] -or $prop.Value -is [long] -or $prop.Value -is [double] -or $prop.Value -is [decimal] -or $prop.Value -is [float])) {
                continue
            }
            $name = $prop.Name
            $val  = [double]$prop.Value
            if ($name -match '_us$|^us_') {
                $val = $val / 1000.0
            }
            Set-PhaseByName -Key $name -ValueMs $val
        }
    }

    if ($null -eq $phases.t4_ms) {
        foreach ($fallbackKey in @('first_pixel_ms', 'total_ms', 'startup_ms', 'ipc_open_ms')) {
            if ($parsed.PSObject.Properties.Name -contains $fallbackKey -and $null -ne $parsed.$fallbackKey) {
                $phases.t4_ms = [double]$parsed.$fallbackKey
                break
            }
        }
        if ($null -eq $phases.t4_ms) {
            foreach ($fallbackUs in @('first_pixel_us', 'total_us', 'startup_us', 'ipc_open_us')) {
                if ($parsed.PSObject.Properties.Name -contains $fallbackUs -and $null -ne $parsed.$fallbackUs) {
                    $phases.t4_ms = [double]$parsed.$fallbackUs / 1000.0
                    break
                }
            }
        }
    }

    return $phases
}

# ---------------------------------------------------------------------------
# Benchmark Runners
# ---------------------------------------------------------------------------
function Invoke-VitroColdBenchmark {
    param(
        [string]$ExePath,
        [string]$ImgPath,
        [int]$Runs,
        [int]$MaxWaitMs,
        [int]$PauseMs,
        [bool]$UseWarp = $false
    )

    $binSizeMb = [math]::Round((Get-Item $ExePath).Length / 1MB, 2)
    $wallSamples = New-Object System.Collections.Generic.List[double]
    $ramSamples  = New-Object System.Collections.Generic.List[double]
    $phaseBuckets = @{
        t0_ms = New-Object System.Collections.Generic.List[double]
        t1_ms = New-Object System.Collections.Generic.List[double]
        t2_ms = New-Object System.Collections.Generic.List[double]
        t3_ms = New-Object System.Collections.Generic.List[double]
        t4_ms = New-Object System.Collections.Generic.List[double]
        t5_ms = New-Object System.Collections.Generic.List[double]
    }
    $traceHits = 0
    $inspectorTriggeredCount = 0

    $modeLabel = if ($UseWarp) { 'Cold Start (WARP)' } else { 'Cold Start' }
    Write-Host "Benchmarking Vitro ($modeLabel) x $Runs runs..." -ForegroundColor Green

    for ($i = 1; $i -le $Runs; $i++) {
        $proc = $null

        try {
            $argList = '--trace-startup --trace-json --trace-exit'
            if ($UseWarp) {
                $argList = "--warp $argList"
            }

            $psi = New-Object System.Diagnostics.ProcessStartInfo
            $psi.FileName = $ExePath
            $psi.Arguments = "$argList `"$ImgPath`""
            $psi.UseShellExecute = $false
            $psi.RedirectStandardOutput = $true
            $psi.RedirectStandardError = $true
            $psi.CreateNoWindow = $true

            $sw = [System.Diagnostics.Stopwatch]::StartNew()
            $proc = [System.Diagnostics.Process]::Start($psi)
            $stdoutTask = $proc.StandardOutput.ReadToEndAsync()
            $stderrTask = $proc.StandardError.ReadToEndAsync()

            $exited = $proc.WaitForExit($MaxWaitMs)
            $sw.Stop()

            if (-not $exited) {
                Stop-ProcessesCleanly -Process $proc
                Write-Warning "Vitro cold run $i timed out after ${MaxWaitMs} ms."
            } else {
                $wallSamples.Add($sw.Elapsed.TotalMilliseconds)
                # Read kernel PeakWorkingSetSize while the OS process handle is still open
                try {
                    $peakBytes = [VitroBench.Win32Probe]::GetPeakWorkingSetBytes($proc.Handle)
                    if ($peakBytes -gt 0) {
                        $ramSamples.Add([math]::Round($peakBytes / 1MB, 2))
                    }
                } catch {}
            }

            [void]$stdoutTask.Wait(2000)
            [void]$stderrTask.Wait(2000)
            $outText = if ($stdoutTask.IsCompleted) { $stdoutTask.Result } else { '' }
            $errText = if ($stderrTask.IsCompleted) { $stderrTask.Result } else { '' }
            $trace = ConvertFrom-StartupTraceOutput -CombinedText ($outText + "`n" + $errText)

            if ($null -ne $trace) {
                $anyPhase = $false
                foreach ($k in @('t0_ms', 't1_ms', 't2_ms', 't3_ms', 't4_ms', 't5_ms')) {
                    if ($null -ne $trace[$k]) {
                        $phaseBuckets[$k].Add([double]$trace[$k])
                        $anyPhase = $true
                    }
                }
                if ($trace.inspector_triggered) {
                    $inspectorTriggeredCount++
                }
                if ($anyPhase) {
                    $traceHits++
                }
            }
        } finally {
            if ($proc -and -not $proc.HasExited) {
                Stop-ProcessesCleanly -Process $proc
            }
            if ($proc) { $proc.Dispose() }
        }

        if ($PauseMs -gt 0 -and $i -lt $Runs) {
            Start-Sleep -Milliseconds $PauseMs
        }
    }

    $primarySamples = if ($phaseBuckets['t4_ms'].Count -gt 0) {
        $phaseBuckets['t4_ms'].ToArray()
    } else {
        $wallSamples.ToArray()
    }
    $method = if ($phaseBuckets['t4_ms'].Count -gt 0) {
        'QPC --trace-json (t4)'
    } else {
        'Process Wall-Clock'
    }

    return [ordered]@{
        viewer              = 'Vitro'
        mode                = $modeLabel
        binary_mb           = $binSizeMb
        runs                = $Runs
        trace_hits          = $traceHits
        inspector_triggered = ($inspectorTriggeredCount -gt 0)
        method              = $method
        latency             = Get-StatsSummary -Values $primarySamples
        wall_latency        = Get-StatsSummary -Values $wallSamples.ToArray()
        ram_mb              = Get-StatsSummary -Values $ramSamples.ToArray()
        phases              = [ordered]@{
            t0_main_ms        = Get-StatsSummary -Values $phaseBuckets['t0_ms'].ToArray()
            t1_window_dwm_ms  = Get-StatsSummary -Values $phaseBuckets['t1_ms'].ToArray()
            t2_d3d11_dcomp_ms = Get-StatsSummary -Values $phaseBuckets['t2_ms'].ToArray()
            t3_decode_ms      = Get-StatsSummary -Values $phaseBuckets['t3_ms'].ToArray()
            t4_first_pixel_ms = Get-StatsSummary -Values $phaseBuckets['t4_ms'].ToArray()
            t5_phase1_hud_ms  = Get-StatsSummary -Values $phaseBuckets['t5_ms'].ToArray()
        }
    }
}

function Invoke-VitroWarmBenchmark {
    param(
        [string]$ExePath,
        [string]$ImgPath,
        [int]$Runs,
        [int]$MaxWaitMs,
        [int]$PauseMs
    )

    if ($Runs -le 0) {
        return $null
    }

    $binSizeMb = [math]::Round((Get-Item $ExePath).Length / 1MB, 2)
    $ipcSamples = New-Object System.Collections.Generic.List[double]
    $ramSamples = New-Object System.Collections.Generic.List[double]
    $daemonIdleRamMb = $null
    $method = 'Named-Pipe IPC'
    $daemon = $null

    Write-Host "Benchmarking Vitro (Warm Standby IPC) x $Runs runs..." -ForegroundColor Green

    try {
        # Launch daemon with `--trace-json` so each IPC open emits exact QPC JSON
        # (`client_qpc_ticks` -> daemon `t4_first_pixel_ms`) on the daemon's stdout!
        $dPsi = New-Object System.Diagnostics.ProcessStartInfo
        $dPsi.FileName = $ExePath
        $dPsi.Arguments = '--daemon --trace-json'
        $dPsi.UseShellExecute = $false
        $dPsi.RedirectStandardOutput = $true
        $dPsi.RedirectStandardError = $true
        $dPsi.CreateNoWindow = $true
        $daemon = [System.Diagnostics.Process]::Start($dPsi)

        # Wait for IPC named pipe to come online (or daemon settle)
        $waitSw = [System.Diagnostics.Stopwatch]::StartNew()
        while ($waitSw.ElapsedMilliseconds -lt 4000 -and -not $daemon.HasExited) {
            try {
                $pipes = [System.IO.Directory]::GetFiles('\\.\pipe\')
                $foundPipe = $pipes | Where-Object { $_ -like '*vitro-ipc*' } | Select-Object -First 1
                if ($foundPipe) { break }
            } catch {}
            Start-Sleep -Milliseconds 25
        }

        if ($daemon.HasExited) {
            Write-Warning 'Vitro --daemon exited immediately; Warm Standby IPC could not start.'
            return $null
        }

        Start-Sleep -Milliseconds 300
        $daemonIdleRamMb = Get-ProcessTreeWorkingSetMb -ProcessIds @($daemon.Id)

        for ($i = 1; $i -le $Runs; $i++) {
            $client = $null
            $hwnd   = [IntPtr]::Zero
            try {
                # Begin async read of the daemon's next trace JSON line before invoking client
                $daemonLineTask = $daemon.StandardOutput.ReadLineAsync()

                # Client intentionally omits --trace-exit / --warp so it takes the <1 ms IPC fast-path
                $cPsi = New-Object System.Diagnostics.ProcessStartInfo
                $cPsi.FileName = $ExePath
                $cPsi.Arguments = "--trace-startup `"$ImgPath`""
                $cPsi.UseShellExecute = $false
                $cPsi.CreateNoWindow = $true

                $sw = [System.Diagnostics.Stopwatch]::StartNew()
                $client = [System.Diagnostics.Process]::Start($cPsi)

                $observedMs = $null
                while ($sw.ElapsedMilliseconds -lt $MaxWaitMs) {
                    if ($daemonLineTask.IsCompleted -and $null -eq $observedMs) {
                        $observedMs = $sw.Elapsed.TotalMilliseconds
                    }
                    $hwnd = [VitroBench.Win32Probe]::FindVisibleWindow(@($daemon.Id))
                    if ($hwnd -ne [IntPtr]::Zero) {
                        if ($null -eq $observedMs) {
                            $observedMs = $sw.Elapsed.TotalMilliseconds
                        }
                        if ($daemonLineTask.IsCompleted) {
                            break
                        }
                    }
                    Start-Sleep -Milliseconds 1
                }

                # Ensure trace line finishes flushing from daemon stdout
                $trace = $null
                if ($daemonLineTask.Wait(1500) -and -not [string]::IsNullOrWhiteSpace($daemonLineTask.Result)) {
                    $trace = ConvertFrom-StartupTraceOutput -CombinedText $daemonLineTask.Result
                }

                Start-Sleep -Milliseconds 100
                $activeRam = Get-ProcessTreeWorkingSetMb -ProcessIds @($daemon.Id)
                if ($null -ne $activeRam) {
                    $ramSamples.Add($activeRam)
                }

                # Close hides the daemon window without terminating the daemon process
                if ($hwnd -ne [IntPtr]::Zero) {
                    [void][VitroBench.Win32Probe]::SendClose($hwnd)
                    $hideSw = [System.Diagnostics.Stopwatch]::StartNew()
                    while ($hideSw.ElapsedMilliseconds -lt 1000) {
                        if ([VitroBench.Win32Probe]::FindVisibleWindow(@($daemon.Id)) -eq [IntPtr]::Zero) {
                            break
                        }
                        Start-Sleep -Milliseconds 10
                    }
                }
                if (-not $client.HasExited) {
                    [void]$client.WaitForExit(1500)
                }

                if ($null -ne $trace -and $null -ne $trace.t4_ms) {
                    $ipcSamples.Add([double]$trace.t4_ms)
                    $method = 'QPC --trace-json (Warm IPC)'
                } elseif ($null -ne $observedMs) {
                    $ipcSamples.Add($observedMs)
                }
            } finally {
                if ($client -and -not $client.HasExited) {
                    Stop-ProcessesCleanly -Process $client
                }
                if ($client) { $client.Dispose() }
            }

            if ($PauseMs -gt 0 -and $i -lt $Runs) {
                Start-Sleep -Milliseconds $PauseMs
            }
        }
    } finally {
        if ($daemon -and -not $daemon.HasExited) {
            try { $daemon.Kill() } catch {}
            try { [void]$daemon.WaitForExit(1500) } catch {}
        }
        if ($daemon) { $daemon.Dispose() }
    }

    return [ordered]@{
        viewer            = 'Vitro'
        mode              = 'Warm Standby (IPC)'
        binary_mb         = $binSizeMb
        daemon_idle_mb    = $daemonIdleRamMb
        runs              = $Runs
        method            = $method
        latency           = Get-StatsSummary -Values $ipcSamples.ToArray()
        ram_mb            = Get-StatsSummary -Values $ramSamples.ToArray()
    }
}

function Get-AppxAppMetadata {
    param([object]$Package)
    if ($null -eq $Package -or [string]::IsNullOrWhiteSpace($Package.InstallLocation)) {
        return $null
    }

    $appId = 'App'
    $exeRel = $null
    $manifestPath = Join-Path $Package.InstallLocation 'AppxManifest.xml'
    if (Test-Path $manifestPath) {
        try {
            [xml]$manifest = Get-Content -Raw -Path $manifestPath
            $appNode = $manifest.SelectSingleNode('//*[local-name()="Application"]')
            if ($appNode) {
                if (-not [string]::IsNullOrWhiteSpace($appNode.GetAttribute('Id'))) {
                    $appId = $appNode.GetAttribute('Id')
                }
                if (-not [string]::IsNullOrWhiteSpace($appNode.GetAttribute('Executable'))) {
                    $exeRel = $appNode.GetAttribute('Executable')
                }
            }
        } catch {}
    }

    $exeFull = $null
    $exeBytes = [int64]0
    if ($exeRel) {
        $cand = Join-Path $Package.InstallLocation $exeRel
        if (Test-Path $cand) {
            $exeFull = $cand
            $exeBytes = (Get-Item -Path $cand -Force).Length
        }
    }

    $codeBytes = [int64]0
    $totalBytes = [int64]0
    $allFiles = Get-ChildItem -Path $Package.InstallLocation -File -Recurse -ErrorAction SilentlyContinue
    foreach ($f in $allFiles) {
        $totalBytes += $f.Length
        if ($f.Extension -in @('.exe', '.dll')) {
            $codeBytes += $f.Length
        }
    }

    # If the manifest executable is a real binary (>= 64 KB, e.g. ImageGlass.exe 45.6 MB), report it directly.
    # If it is a tiny MSIX bootstrapper stub (< 64 KB, e.g. WinUI3 Photos.exe 11 KB), report the package's .exe+.dll code size.
    $binaryMb = $null
    $binaryNote = ''
    if ($exeBytes -ge 65536) {
        $binaryMb = [math]::Round($exeBytes / 1MB, 2)
    } elseif ($codeBytes -gt 0) {
        $binaryMb = [math]::Round($codeBytes / 1MB, 2)
        $binaryNote = 'MSIX exe+dll'
    } elseif ($totalBytes -gt 0) {
        $binaryMb = [math]::Round($totalBytes / 1MB, 2)
        $binaryNote = 'MSIX pkg'
    }

    return [ordered]@{
        AppId          = $appId
        Aumid          = "$($Package.PackageFamilyName)!$appId"
        ExeFullPath    = $exeFull
        ExeBytes       = $exeBytes
        BinaryMb       = $binaryMb
        BinaryNote     = $binaryNote
        PackageTotalMb = [math]::Round($totalBytes / 1MB, 2)
    }
}

function Find-AppxFileProgId {
    param(
        [string]$Aumid,
        [string]$FileExtension = '.png'
    )
    if ([string]::IsNullOrWhiteSpace($Aumid)) {
        return $null
    }
    $ext = if ($FileExtension.StartsWith('.')) { $FileExtension.ToLowerInvariant() } else { '.' + $FileExtension.ToLowerInvariant() }

    # 1. Preferred: look up ProgID directly under HKCR\<ext>\OpenWithProgids
    $openWith = Get-Item "Registry::HKEY_CLASSES_ROOT\$ext\OpenWithProgids" -ErrorAction SilentlyContinue
    if ($openWith) {
        foreach ($progId in $openWith.Property) {
            if ([string]::IsNullOrWhiteSpace($progId)) { continue }
            $appKey = Get-ItemProperty "Registry::HKEY_CLASSES_ROOT\$progId\Application" -ErrorAction SilentlyContinue
            if ($appKey -and $appKey.PSObject.Properties.Name -contains 'AppUserModelID' -and $appKey.AppUserModelID -eq $Aumid) {
                return $progId
            }
        }
    }

    # 2. Fallback: scan HKCR\AppX* file-contract keys matching the exact AUMID
    $appxKeys = Get-ChildItem 'Registry::HKEY_CLASSES_ROOT' -Name -ErrorAction SilentlyContinue | Where-Object { $_ -like 'AppX*' }
    foreach ($progId in $appxKeys) {
        $appKey = Get-ItemProperty "Registry::HKEY_CLASSES_ROOT\$progId\Application" -ErrorAction SilentlyContinue
        if ($appKey -and $appKey.PSObject.Properties.Name -contains 'AppUserModelID' -and $appKey.AppUserModelID -eq $Aumid) {
            $openKey = Get-ItemProperty "Registry::HKEY_CLASSES_ROOT\$progId\Shell\open" -ErrorAction SilentlyContinue
            if ($openKey -and $openKey.PSObject.Properties.Name -contains 'ContractId' -and $openKey.ContractId -eq 'Windows.File') {
                return $progId
            }
        }
    }

    return $null
}

function Resolve-AppBinaryFootprint {
    param(
        [string]$ExePath,
        [string]$AppxNamePattern = ''
    )
    $item = Get-Item -Path $ExePath -Force -ErrorAction SilentlyContinue
    $isStub = $false
    if ($item) {
        $isReparse = (($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0)
        $isWinApps = ($item.FullName -match '\\Microsoft\\WindowsApps\\')
        if ($isReparse -or $isWinApps -or $item.Length -lt 20480) {
            $isStub = $true
        }
    } else {
        $isStub = $true
    }

    if (-not $isStub) {
        return [ordered]@{
            BinaryMb       = [math]::Round($item.Length / 1MB, 2)
            BinaryNote     = ''
            PackageTotalMb = $null
            RealExePath    = $item.FullName
        }
    }

    # Resolve real MSIX package executable behind WindowsApps execution alias or stub
    $patterns = New-Object System.Collections.Generic.List[string]
    if (-not [string]::IsNullOrWhiteSpace($AppxNamePattern)) {
        $patterns.Add($AppxNamePattern)
    }
    if ($ExePath) {
        $stem = [System.IO.Path]::GetFileNameWithoutExtension($ExePath)
        if (-not [string]::IsNullOrWhiteSpace($stem)) {
            $patterns.Add("*$stem*")
        }
    }

    foreach ($pat in $patterns) {
        $pkg = Get-AppxPackage -Name $pat -ErrorAction SilentlyContinue | Select-Object -First 1
        if ($pkg) {
            $meta = Get-AppxAppMetadata -Package $pkg
            if ($meta -and $null -ne $meta.BinaryMb) {
                return [ordered]@{
                    BinaryMb       = $meta.BinaryMb
                    BinaryNote     = $meta.BinaryNote
                    PackageTotalMb = $meta.PackageTotalMb
                    RealExePath    = if ($meta.ExeFullPath) { $meta.ExeFullPath } else { $ExePath }
                }
            }
        }
    }

    return [ordered]@{
        BinaryMb       = if ($item -and $item.Length -gt 0) { [math]::Round($item.Length / 1MB, 2) } else { $null }
        BinaryNote     = 'stub'
        PackageTotalMb = $null
        RealExePath    = $ExePath
    }
}

function Find-InstalledCompetitors {
    param([string]$FileExtension = '.png')
    $found = New-Object System.Collections.Generic.List[hashtable]

    # 1. Windows Photos (MSIX / WinUI 3)
    $photosPkg = Get-AppxPackage -Name 'Microsoft.Windows.Photos' -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($photosPkg) {
        $meta = Get-AppxAppMetadata -Package $photosPkg
        $aumid = if ($meta) { $meta.Aumid } else { "$($photosPkg.PackageFamilyName)!App" }
        $progId = Find-AppxFileProgId -Aumid $aumid -FileExtension $FileExtension
        $found.Add(@{
            Name           = 'Windows Photos'
            Type           = 'Appx'
            Aumid          = $aumid
            ProgId         = $progId
            ExePath        = if ($meta -and $meta.ExeFullPath) { $meta.ExeFullPath } else { Join-Path $photosPkg.InstallLocation 'Photos.exe' }
            BinaryMb       = if ($meta) { $meta.BinaryMb } else { $null }
            BinaryNote     = if ($meta) { $meta.BinaryNote } else { '' }
            PackageTotalMb = if ($meta) { $meta.PackageTotalMb } else { $null }
            ProcessNames   = @('Photos', 'PhotosApp', 'Microsoft.Photos')
        })
    }

    # 2. IrfanView
    $irfanCandidates = @(
        "${env:ProgramFiles}\IrfanView\i_view64.exe",
        "${env:ProgramFiles(x86)}\IrfanView\i_view32.exe",
        (Join-Path $env:USERPROFILE 'scoop\apps\irfanview\current\i_view64.exe')
    )
    $irfanCmd = Get-Command 'i_view64.exe', 'i_view32.exe' -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($irfanCmd) { $irfanCandidates += $irfanCmd.Source }
    $irfanPath = $irfanCandidates | Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1
    if ($irfanPath) {
        $fp = Resolve-AppBinaryFootprint -ExePath $irfanPath -AppxNamePattern '*IrfanView*'
        $found.Add(@{
            Name           = 'IrfanView'
            Type           = 'Win32'
            ExePath        = $irfanPath
            BinaryMb       = $fp.BinaryMb
            BinaryNote     = $fp.BinaryNote
            PackageTotalMb = $fp.PackageTotalMb
            ProcessNames   = @([System.IO.Path]::GetFileNameWithoutExtension($irfanPath))
        })
    }

    # 3. ImageGlass
    $igCandidates = @(
        "${env:ProgramFiles}\ImageGlass\ImageGlass.exe",
        (Join-Path $env:LOCALAPPDATA 'Programs\ImageGlass\ImageGlass.exe'),
        (Join-Path $env:USERPROFILE 'scoop\apps\imageglass\current\ImageGlass.exe')
    )
    $igCmd = Get-Command 'ImageGlass.exe' -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($igCmd) { $igCandidates += $igCmd.Source }
    $igPath = $igCandidates | Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1
    if ($igPath) {
        $fp = Resolve-AppBinaryFootprint -ExePath $igPath -AppxNamePattern '*ImageGlass*'
        $found.Add(@{
            Name           = 'ImageGlass'
            Type           = 'Win32'
            ExePath        = $igPath
            BinaryMb       = $fp.BinaryMb
            BinaryNote     = $fp.BinaryNote
            PackageTotalMb = $fp.PackageTotalMb
            ProcessNames   = @('ImageGlass')
        })
    }

    # 4. Oculante
    $ocCandidates = @(
        "${env:ProgramFiles}\Oculante\oculante.exe",
        (Join-Path $env:LOCALAPPDATA 'Programs\Oculante\oculante.exe'),
        (Join-Path $env:USERPROFILE '.cargo\bin\oculante.exe'),
        (Join-Path $env:USERPROFILE 'scoop\apps\oculante\current\oculante.exe')
    )
    $ocCmd = Get-Command 'oculante.exe' -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($ocCmd) { $ocCandidates += $ocCmd.Source }
    $ocPath = $ocCandidates | Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1
    if ($ocPath) {
        $fp = Resolve-AppBinaryFootprint -ExePath $ocPath -AppxNamePattern '*Oculante*'
        $found.Add(@{
            Name           = 'Oculante'
            Type           = 'Win32'
            ExePath        = $ocPath
            BinaryMb       = $fp.BinaryMb
            BinaryNote     = $fp.BinaryNote
            PackageTotalMb = $fp.PackageTotalMb
            ProcessNames   = @('oculante')
        })
    }

    return $found
}

function Invoke-CompetitorBenchmark {
    param(
        [hashtable]$Competitor,
        [string]$ImgPath,
        [int]$Runs,
        [int]$MaxWaitMs,
        [int]$PauseMs
    )

    $latSamples = New-Object System.Collections.Generic.List[double]
    $ramSamples = New-Object System.Collections.Generic.List[double]

    Write-Host "Benchmarking $($Competitor.Name) x $Runs runs..." -ForegroundColor Yellow

    Stop-ProcessesCleanly -Process $null -ExtraNames $Competitor.ProcessNames
    Start-Sleep -Milliseconds 300

    for ($i = 1; $i -le $Runs; $i++) {
        $proc = $null
        $hwnd = [IntPtr]::Zero
        $pidList = @()

        try {
            $sw = [System.Diagnostics.Stopwatch]::StartNew()
            if ($Competitor.Type -eq 'Appx') {
                $activatedPid = 0
                if (-not [string]::IsNullOrWhiteSpace($Competitor.ProgId)) {
                    try {
                        $activatedPid = [VitroBench.Win32Probe]::LaunchViaProgId($Competitor.ProgId, $ImgPath)
                    } catch {
                        $activatedPid = [VitroBench.Win32Probe]::ActivateAppForFile($Competitor.Aumid, $ImgPath)
                    }
                } else {
                    $activatedPid = [VitroBench.Win32Probe]::ActivateAppForFile($Competitor.Aumid, $ImgPath)
                }
                if ($activatedPid -gt 0) {
                    $pidList = @($activatedPid)
                    try { $proc = Get-Process -Id $activatedPid -ErrorAction SilentlyContinue } catch {}
                }
            } else {
                $psi = New-Object System.Diagnostics.ProcessStartInfo
                $psi.FileName = $Competitor.ExePath
                $psi.Arguments = "`"$ImgPath`""
                $psi.UseShellExecute = $false
                $proc = [System.Diagnostics.Process]::Start($psi)
                $pidList = @($proc.Id)
            }

            $visibleMs = $null
            while ($sw.ElapsedMilliseconds -lt $MaxWaitMs) {
                $allPids = New-Object System.Collections.Generic.List[int]
                foreach ($p in $pidList) { if ($p -gt 0) { $allPids.Add($p) } }
                foreach ($n in $Competitor.ProcessNames) {
                    $named = Get-Process -Name $n -ErrorAction SilentlyContinue
                    foreach ($np in $named) { $allPids.Add($np.Id) }
                }
                if ($allPids.Count -gt 0) {
                    $hwnd = [VitroBench.Win32Probe]::FindVisibleWindow($allPids.ToArray())
                    if ($hwnd -ne [IntPtr]::Zero) {
                        $visibleMs = $sw.Elapsed.TotalMilliseconds
                        break
                    }
                }
                Start-Sleep -Milliseconds 2
            }

            if ($null -ne $visibleMs) {
                $latSamples.Add($visibleMs)
            }

            Start-Sleep -Milliseconds 200
            $ram = Get-ProcessTreeWorkingSetMb -ProcessIds $pidList -ProcessNames $Competitor.ProcessNames
            if ($null -ne $ram) {
                $ramSamples.Add($ram)
            }
        } catch {
            Write-Warning "Run $i failed for $($Competitor.Name): $($_.Exception.Message)"
        } finally {
            Stop-ProcessesCleanly -Process $proc -WindowHandle $hwnd -ExtraNames $Competitor.ProcessNames
            if ($proc) { $proc.Dispose() }
        }

        if ($PauseMs -gt 0 -and $i -lt $Runs) {
            Start-Sleep -Milliseconds $PauseMs
        }
    }

    return [ordered]@{
        viewer           = $Competitor.Name
        mode             = 'Cold Start'
        binary_mb        = $Competitor.BinaryMb
        binary_note      = $Competitor.BinaryNote
        package_total_mb = $Competitor.PackageTotalMb
        runs             = $Runs
        method           = 'Win32 First Visible Window'
        latency          = Get-StatsSummary -Values $latSamples.ToArray()
        ram_mb           = Get-StatsSummary -Values $ramSamples.ToArray()
    }
}

# ---------------------------------------------------------------------------
# Main Execution
# ---------------------------------------------------------------------------
if ($ShowStandbyPurgeNotes) {
    Write-Host @'
[Cold-Disk Standby List Purge Note]
Windows caches recently read files in the OS Standby Memory List, which can make
subsequent cold-start iterations faster than a first-ever disk read. For strict
cold-disk comparisons, run an elevated terminal and purge the standby list between
runs using Sysinternals RAMMap (`RAMMap64.exe -Et`) or EmptyStandbyList.
'@ -ForegroundColor DarkCyan
}

$resolvedImage = Resolve-BenchmarkImage -RequestedPath $ImagePath
$envInfo       = Get-HostEnvironmentInfo -ImgPath $resolvedImage

$results    = New-Object System.Collections.Generic.List[object]
$vitroCold  = $null
$vitroWarm  = $null

if (-not $SkipVitro) {
    if (-not (Test-Path $VitroExe)) {
        Write-Warning "Vitro release binary not found at '$VitroExe'. Build it first with: cargo build --release --package vitro-app --bin vitro"
    } else {
        $resolvedExe = (Resolve-Path $VitroExe).Path
        $vitroCold = Invoke-VitroColdBenchmark -ExePath $resolvedExe -ImgPath $resolvedImage -Runs $ColdRuns -MaxWaitMs $TimeoutMs -PauseMs $CoolDownMs -UseWarp ([bool]$ForceWarp)
        $results.Add($vitroCold)

        if ($WarmRuns -gt 0 -and -not $ForceWarp) {
            $vitroWarm = Invoke-VitroWarmBenchmark -ExePath $resolvedExe -ImgPath $resolvedImage -Runs $WarmRuns -MaxWaitMs $TimeoutMs -PauseMs $CoolDownMs
            if ($null -ne $vitroWarm) {
                $results.Add($vitroWarm)
            }
        } elseif ($WarmRuns -gt 0 -and $ForceWarp) {
            Write-Host 'Skipping Warm Standby IPC runs because -ForceWarp bypasses IPC handoff.' -ForegroundColor DarkYellow
        }
    }
}

$detectedCompetitors = @()
if (-not $SkipCompetitors) {
    $imgExt = [System.IO.Path]::GetExtension($resolvedImage)
    $detectedCompetitors = @(Find-InstalledCompetitors -FileExtension $imgExt)
    foreach ($comp in $detectedCompetitors) {
        $compRes = Invoke-CompetitorBenchmark -Competitor $comp -ImgPath $resolvedImage -Runs $ColdRuns -MaxWaitMs $TimeoutMs -PauseMs $CoolDownMs
        $results.Add($compRes)
    }
}

# ---------------------------------------------------------------------------
# Render Markdown Report
# ---------------------------------------------------------------------------
$md = New-Object System.Collections.Generic.List[string]
$md.Add('## Vitro Startup Race Benchmark Report')
$md.Add('')
$md.Add('### Test Environment')
$md.Add('')
$md.Add("- **OS:** $($envInfo.os_name)")
$md.Add("- **CPU:** $($envInfo.cpu)")
$md.Add("- **GPU:** $($envInfo.gpu)$(if ($envInfo.refresh_hz) { " @ $($envInfo.refresh_hz) Hz" })")
$md.Add("- **Test Image:** ``$($envInfo.image_name)`` ($($envInfo.image_dims), $($envInfo.image_size_mb) MB)")
$md.Add("- **Iterations:** $ColdRuns cold runs / $(if ($ForceWarp) { 0 } else { $WarmRuns }) warm IPC runs")
$md.Add("- **Timestamp (UTC):** $($envInfo.timestamp_utc)")
$md.Add('')

$md.Add('### Startup Latency, Memory & Binary Size Comparison')
$md.Add('')
$md.Add('| Viewer | Mode | Binary (MB) | First Pixel / Window p50 (ms) | p95 (ms) | Working-Set RAM p50 (MB) | Measurement Method |')
$md.Add('|---|---|---:|---:|---:|---:|---|')

foreach ($r in $results) {
    $binStr = Format-Metric -Value $r.binary_mb
    if (($r.Keys -contains 'binary_note') -and -not [string]::IsNullOrWhiteSpace([string]$r.binary_note) -and $binStr -ne 'N/A') {
        $binStr = "$binStr *($($r.binary_note))*"
    }
    $p50Str = if ($r.latency) { Format-Metric -Value $r.latency.p50 } else { 'N/A' }
    $p95Str = if ($r.latency) { Format-Metric -Value $r.latency.p95 } else { 'N/A' }
    $ramStr = if ($r.ram_mb)  { Format-Metric -Value $r.ram_mb.p50 }  else { 'N/A' }
    $md.Add("| **$($r.viewer)** | $($r.mode) | $binStr | **$p50Str** | $p95Str | $ramStr | $($r.method) |")
}

if ($results.Count -eq 0) {
    $md.Add('| _(no viewers benchmarked)_ | — | — | — | — | — | — |')
}

if ($null -ne $vitroWarm -and $null -ne $vitroWarm.daemon_idle_mb) {
    $md.Add('')
    $md.Add("> **Warm Standby Daemon Idle Footprint:** $($vitroWarm.daemon_idle_mb) MB working-set RAM (0% CPU when idle).")
}

if ($null -ne $vitroCold -and $vitroCold.trace_hits -gt 0) {
    $md.Add('')
    $md.Add('### Vitro `--trace-startup` Microsecond Phase Breakdown (Cold Start)')
    $md.Add('')
    $md.Add('| Phase | Milestone | p50 (ms) | p95 (ms) | Min (ms) |')
    $md.Add('|---|---|---:|---:|---:|')

    $phaseDefs = @(
        @('t0', 'Process `main()` entry',                         $vitroCold.phases.t0_main_ms),
        @('t1', '`CreateWindowExW` + DWM Acrylic/Mica ready',     $vitroCold.phases.t1_window_dwm_ms),
        @('t2', '`D3D11CreateDevice` + DirectComposition ready',  $vitroCold.phases.t2_d3d11_dcomp_ms),
        @('t3', 'File `mmap` + SIMD decode complete',             $vitroCold.phases.t3_decode_ms),
        @('t4', 'GPU texture upload + first `Present()` visible', $vitroCold.phases.t4_first_pixel_ms),
        @('t5', 'Phase 1 post-paint HUD & folder scan ready',     $vitroCold.phases.t5_phase1_hud_ms)
    )

    foreach ($pd in $phaseDefs) {
        $st = $pd[2]
        if ($null -ne $st) {
            $md.Add("| ``$($pd[0])`` | $($pd[1]) | $(Format-Metric -Value $st.p50) | $(Format-Metric -Value $st.p95) | $(Format-Metric -Value $st.min) |")
        }
    }

    $inspNote = if ($vitroCold.inspector_triggered) { 'Triggered' } else { '0.00 (not triggered)' }
    $md.Add("| ``p2`` | Lazy Option 2 GPU Inspector cost | $inspNote | — | — |")
}

$markdownText = ($md -join "`n") + "`n"
Write-Host ''
Write-Output $markdownText

if (-not [string]::IsNullOrWhiteSpace($OutputMarkdown)) {
    $mdDir = Split-Path -Parent $OutputMarkdown
    if ($mdDir -and -not (Test-Path $mdDir)) {
        New-Item -ItemType Directory -Force -Path $mdDir | Out-Null
    }
    [System.IO.File]::WriteAllText($OutputMarkdown, $markdownText, (New-Object System.Text.UTF8Encoding($false)))
    Write-Host "Saved Markdown report to $OutputMarkdown" -ForegroundColor Cyan
}

if (-not [string]::IsNullOrWhiteSpace($OutputJson)) {
    $jsonDir = Split-Path -Parent $OutputJson
    if ($jsonDir -and -not (Test-Path $jsonDir)) {
        New-Item -ItemType Directory -Force -Path $jsonDir | Out-Null
    }
    $payload = [ordered]@{
        environment = $envInfo
        results     = $results
    }
    $jsonText = $payload | ConvertTo-Json -Depth 8
    [System.IO.File]::WriteAllText($OutputJson, $jsonText + "`n", (New-Object System.Text.UTF8Encoding($false)))
    Write-Host "Saved raw JSON telemetry to $OutputJson" -ForegroundColor Cyan
}
