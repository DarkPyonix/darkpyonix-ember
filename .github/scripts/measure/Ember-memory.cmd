<# : Measures the memory of the Ember that is running on this computer. Double-click it.
@echo off
title Ember memory
set "EMBER_MEMORY_FILE=%~f0"
powershell -NoProfile -ExecutionPolicy Bypass -Command "& ([scriptblock]::Create([IO.File]::ReadAllText($env:EMBER_MEMORY_FILE, [Text.Encoding]::UTF8)))"
if not defined EMBER_MEMORY_OUT pause
exit /b
#>
# It only reads: it installs, changes, starts and sends nothing. The result is on the screen and in
# the text file Ember-memory-<time>.txt beside this file (or on the desktop when that folder cannot
# be written). It holds sizes, the names of system files and of the graphics card. It does not hold
# window titles, folders, the computer's or the user's name, or anything Ember shows.
# (SPEC NFR-L1. EMBER_MEMORY_OUT, for the test in CI, names the result file.)
$ErrorActionPreference = 'Stop'
try { [Console]::OutputEncoding = New-Object Text.UTF8Encoding $false } catch { }
Add-Type -IgnoreWarnings -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Text.RegularExpressions;

public static class EmberMemory {
    [StructLayout(LayoutKind.Sequential)] struct Info {
        public IntPtr Base, Allocation; public uint AllocationProtect; public ushort Partition, Pad;
        public IntPtr Size; public uint State, Protect, Type, Pad2;
    }
    [StructLayout(LayoutKind.Sequential)] struct Page { public IntPtr Address, Flags; }
    [StructLayout(LayoutKind.Sequential)] public struct Rect { public int Left, Top, Right, Bottom; }
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)] struct Monitor {
        public int Size; public Rect All, Work; public int Flags;
    }
    delegate bool OnWindow(IntPtr window, IntPtr value);
    delegate bool OnMonitor(IntPtr monitor, IntPtr dc, IntPtr rect, IntPtr value);
    [DllImport("kernel32", SetLastError = true)] static extern IntPtr OpenProcess(uint access, bool inherit, int pid);
    [DllImport("kernel32")] static extern bool CloseHandle(IntPtr handle);
    [DllImport("kernel32")] static extern IntPtr VirtualQueryEx(IntPtr process, IntPtr at, out Info info, IntPtr size);
    [DllImport("kernel32", SetLastError = true)] static extern bool K32QueryWorkingSetEx(IntPtr process, [In, Out] Page[] pages, int size);
    [DllImport("kernel32", CharSet = CharSet.Unicode)] static extern int K32GetMappedFileNameW(IntPtr process, IntPtr at, StringBuilder name, int size);
    [DllImport("kernel32")] static extern bool ReadProcessMemory(IntPtr process, IntPtr at, byte[] buffer, IntPtr size, out IntPtr got);
    [DllImport("user32")] static extern IntPtr SetThreadDpiAwarenessContext(IntPtr context);
    [DllImport("user32")] static extern bool EnumWindows(OnWindow each, IntPtr value);
    [DllImport("user32")] static extern bool EnumDisplayMonitors(IntPtr dc, IntPtr clip, OnMonitor each, IntPtr value);
    [DllImport("user32", CharSet = CharSet.Unicode)] static extern bool GetMonitorInfoW(IntPtr monitor, ref Monitor info);
    [DllImport("shcore")] static extern int GetDpiForMonitor(IntPtr monitor, int kind, out uint x, out uint y);
    [DllImport("user32")] static extern uint GetWindowThreadProcessId(IntPtr window, out int pid);
    [DllImport("user32")] static extern bool GetClientRect(IntPtr window, out Rect area);
    [DllImport("user32", CharSet = CharSet.Unicode)] static extern int GetClassNameW(IntPtr window, StringBuilder name, int size);
    [DllImport("user32")] static extern bool IsWindowVisible(IntPtr window);
    [DllImport("user32")] static extern bool IsIconic(IntPtr window);
    [DllImport("user32")] static extern uint GetDpiForWindow(IntPtr window);

    const int PAGE = 4096;
    static readonly Regex Graphics = new Regex(@"^(d3d|dxgi|dcomp|dxcore|dxcompiler|dxil|warp|opengl32|vulkan|nv|ati|amd|aticfx|ig[a-z0-9]*(umd|icd|dx|gmm|c)|vm3d)", RegexOptions.IgnoreCase);
    static readonly Regex Font = new Regex(@"(\.(ttf|otf|ttc|fon)$|\\fontcache)", RegexOptions.IgnoreCase);

    class Region { public long Allocation, Committed, Ws, PrivateWs; public uint Protect, Type; public string File; public bool FirstInRam; }

    static string SizeClass(long size) {
        long limit = 64 * 1024;
        while (size > limit) limit *= 2;
        return limit < 1048576 ? "allocations to " + limit / 1024 + " KiB" : "allocations to " + limit / 1048576 + " MiB";
    }

    static void Add(Dictionary<string, long[]> sums, string key, long committed, long ws, long privateWs) {
        long[] row;
        if (!sums.TryGetValue(key, out row)) sums[key] = row = new long[3];
        row[0] += committed; row[1] += ws; row[2] += privateWs;
    }

    static void Print(StringBuilder text, string heading, Dictionary<string, long[]> sums, int top) {
        var rows = new List<KeyValuePair<string, long[]>>(sums);
        rows.Sort((a, b) => b.Value[1] != a.Value[1] ? b.Value[1].CompareTo(a.Value[1]) : b.Value[0].CompareTo(a.Value[0]));
        text.AppendFormat("  {0,-62} {1,10} {2,9} {3,10}\r\n", heading, "committed", "ws", "private_ws");
        long[] all = new long[3], rest = new long[3];
        for (int i = 0; i < rows.Count; i++) {
            long[] v = rows[i].Value;
            for (int j = 0; j < 3; j++) { all[j] += v[j]; if (i >= top) rest[j] += v[j]; }
            if (i < top) Row(text, rows[i].Key, v);
        }
        if (rows.Count > top) Row(text, (rows.Count - top) + " more", rest);
        Row(text, "all", all);
    }

    static void Row(StringBuilder text, string name, long[] v) {
        text.AppendFormat(System.Globalization.CultureInfo.InvariantCulture, "  {0,-62} {1,10:F1} {2,9:F1} {3,10:F1}\r\n",
            name, v[0] / 1048576.0, v[1] / 1048576.0, v[2] / 1048576.0);
    }

    /// Who holds the memory of a process, as memmap.py tells it.
    public static string Map(int pid) {
        IntPtr process = OpenProcess(0x0400 | 0x0010, false, pid);
        if (process == IntPtr.Zero) return "  not readable (Windows error " + Marshal.GetLastWin32Error() + ")\r\n";
        var regions = new List<Region>();
        var allocations = new Dictionary<long, List<Region>>();
        var owners = new Dictionary<string, long[]>();
        var parts = new Dictionary<string, long[]>();
        try {
            long at = 0;
            Info info;
            while (VirtualQueryEx(process, new IntPtr(at), out info, new IntPtr(Marshal.SizeOf(typeof(Info)))) != IntPtr.Zero) {
                long start = info.Base.ToInt64(), size = info.Size.ToInt64();
                if (info.State == 0x1000) {
                    var region = new Region { Allocation = info.Allocation.ToInt64(), Committed = size, Protect = info.Protect, Type = info.Type, File = "" };
                    for (long first = 0, count = size / PAGE; first < count; first += 65536) {
                        var pages = new Page[Math.Min(65536, count - first)];
                        for (int i = 0; i < pages.Length; i++) pages[i].Address = new IntPtr(start + (first + i) * PAGE);
                        if (!K32QueryWorkingSetEx(process, pages, pages.Length * Marshal.SizeOf(typeof(Page)))) continue;
                        for (int i = 0; i < pages.Length; i++) {
                            long flags = pages[i].Flags.ToInt64();
                            if ((flags & 1) == 0) continue;
                            region.Ws += PAGE;
                            if ((flags >> 15 & 1) == 0) region.PrivateWs += PAGE;
                            if (first + i == 0) region.FirstInRam = true;
                        }
                    }
                    if (info.Type != 0x20000) {
                        var name = new StringBuilder(1024);
                        K32GetMappedFileNameW(process, info.Base, name, 1024);
                        region.File = name.ToString();
                        regions.Add(region);
                    } else {
                        List<Region> own;
                        if (!allocations.TryGetValue(region.Allocation, out own)) allocations[region.Allocation] = own = new List<Region>();
                        own.Add(region);
                        if (start != region.Allocation) region.FirstInRam = false;
                    }
                }
                at = start + size;
            }
            foreach (var allocation in allocations) {
                long committed = 0, ws = 0, privateWs = 0;
                bool guard = false, code = false, head = false;
                foreach (var r in allocation.Value) {
                    committed += r.Committed; ws += r.Ws; privateWs += r.PrivateWs;
                    guard |= (r.Protect & 0x100) != 0; code |= (r.Protect & 0xF0) != 0; head |= r.FirstInRam;
                }
                string owner = guard ? "thread stacks" : code ? "generated code" : head && IsHeap(process, allocation.Key) ? "C and Rust heap" : "other private memory";
                Add(owners, owner, committed, ws, privateWs);
                Add(parts, owner == "other private memory" ? owner + ": " + SizeClass(committed) : owner, committed, ws, privateWs);
            }
            foreach (var r in regions) {
                // The name of the file alone: its folder can hold the user's name.
                string file = r.File.Substring(r.File.LastIndexOf('\\') + 1), owner, part;
                if (r.Type == 0x1000000) {
                    string use = (r.Protect & 0xF0) != 0 ? "code" : (r.Protect & 0x0C) != 0 ? "data" : "constants";
                    owner = file.EndsWith(".exe", StringComparison.OrdinalIgnoreCase) ? "program " + use : Graphics.IsMatch(file) ? "graphics libraries" : "other libraries";
                    part = owner + ": " + file + " " + use;
                } else if (Font.IsMatch(r.File)) {
                    owner = "fonts"; part = "fonts: " + file;
                } else {
                    // A document's name is nobody's business.
                    owner = part = file == "" ? "shared memory" : "other files";
                }
                Add(owners, owner, r.Committed, r.Ws, r.PrivateWs);
                Add(parts, part, r.Committed, r.Ws, r.PrivateWs);
            }
        } finally { CloseHandle(process); }
        var text = new StringBuilder();
        Print(text, "owner", owners, 20);
        text.Append("\r\n");
        Print(text, "part", parts, 45);
        return text.ToString();
    }

    static bool IsHeap(IntPtr process, long at) {
        var head = new byte[32];
        IntPtr got;
        if (!ReadProcessMemory(process, new IntPtr(at), head, new IntPtr(32), out got) || got.ToInt64() != 32) return false;
        uint mark = BitConverter.ToUInt32(head, 16);
        return mark == 0xFFEEFFEE || mark == 0xDDEEDDEE;
    }

    /// The monitors and the windows of `pids`, in real pixels. A window's title is left out.
    public static string Screens(int[] pids) {
        var text = new StringBuilder();
        IntPtr before = SetThreadDpiAwarenessContext(new IntPtr(-4));
        try {
            EnumDisplayMonitors(IntPtr.Zero, IntPtr.Zero, (monitor, dc, rect, value) => {
                var info = new Monitor { Size = Marshal.SizeOf(typeof(Monitor)) };
                uint x = 0, y;
                GetMonitorInfoW(monitor, ref info);
                GetDpiForMonitor(monitor, 0, out x, out y);
                text.AppendFormat("monitor {0}x{1} scale {2}%\r\n", info.All.Right - info.All.Left, info.All.Bottom - info.All.Top, x * 100 / 96);
                return true;
            }, IntPtr.Zero);
            EnumWindows((window, value) => {
                int pid;
                Rect area;
                GetWindowThreadProcessId(window, out pid);
                if (Array.IndexOf(pids, pid) < 0) return true;
                GetClientRect(window, out area);
                var name = new StringBuilder(256);
                GetClassNameW(window, name, 256);
                text.AppendFormat("window process={0} class={1} {2}x{3} scale {4}% {5}\r\n", pid, name, area.Right, area.Bottom, GetDpiForWindow(window) * 100 / 96,
                    !IsWindowVisible(window) ? "hidden" : IsIconic(window) ? "minimized" : "visible");
                return true;
            }, IntPtr.Zero);
        } finally { SetThreadDpiAwarenessContext(before); }
        return text.ToString();
    }
}
'@

function Mb($bytes) { ([double]$bytes / 1MB).ToString('F1', [Globalization.CultureInfo]::InvariantCulture) }
$lines = New-Object Collections.Generic.List[string]
function Say($text) { $lines.Add($text); Write-Host $text }

$all = @(Get-CimInstance Win32_Process)
$pids = New-Object Collections.Generic.List[int]
foreach ($p in $all) { if ($p.Name -match '^ember-(app|server|node|web-window|ide-webview)') { $pids.Add([int]$p.ProcessId) } }
if (-not ($all | Where-Object { $_.Name -match '^ember-app' })) {
    Write-Host ''
    Write-Host 'Ember가 켜져 있지 않습니다. Ember를 켜고 평소 화면이 나온 뒤에 이 파일을 다시 더블클릭해 주세요.'
    Write-Host 'Ember is not running. Start it, wait for your usual screen, then double-click this file again.'
    if ($env:EMBER_MEMORY_OUT) { exit 1 }
    return
}
# What Ember started counts too, such as WebView2. A parent younger than its child took an old number.
do {
    $more = $false
    foreach ($p in $all) {
        $parent = $all | Where-Object { $_.ProcessId -eq $p.ParentProcessId } | Select-Object -First 1
        if ($pids.Contains([int]$p.ProcessId) -or -not $parent -or -not $pids.Contains([int]$parent.ProcessId)) { continue }
        if ($parent.CreationDate -gt $p.CreationDate) { continue }
        $pids.Add([int]$p.ProcessId); $more = $true
    }
} while ($more)

# The values of one moment first: reading the map after this can bring pages back into RAM.
$memory = @(Get-CimInstance Win32_PerfRawData_PerfProc_Process | Where-Object { $pids.Contains([int]$_.IDProcess) })
$gpu = $null
try { $gpu = @(Get-CimInstance Win32_PerfRawData_GPUPerformanceCounters_GPUProcessMemory) } catch { }

Write-Host ''
Write-Host '재는 중입니다. Ember는 그대로 두세요. 몇 초 걸립니다.'
Write-Host ''
Say 'Ember memory, in MB. Nothing was installed, changed or sent.'
$system = Get-CimInstance Win32_OperatingSystem
Say "windows $($system.Version), RAM $(Mb ([double]$system.TotalVisibleMemorySize * 1KB)), free $(Mb ([double]$system.FreePhysicalMemory * 1KB))"
foreach ($card in Get-CimInstance Win32_VideoController) { Say "graphics card: $($card.Name), driver $($card.DriverVersion)" }
Say ([EmberMemory]::Screens($pids.ToArray()).TrimEnd())
Say ''
Say ('{0,-26} {1,7} {2,9} {3,11} {4,10} {5,9} {6,14} {7,11}' -f 'process', 'id', 'ws', 'private_ws', 'committed', 'shared', 'gpu_dedicated', 'gpu_shared')
$sum = @(0.0) * 6
foreach ($m in $memory | Sort-Object { -[double]$_.WorkingSet }) {
    $mine = @($gpu | Where-Object { $_ -and $_.Name -like "pid_$($m.IDProcess)_*" })
    $v = @([double]$m.WorkingSet, [double]$m.WorkingSetPrivate, [double]$m.PrivateBytes, ([double]$m.WorkingSet - [double]$m.WorkingSetPrivate),
        [double]($mine | Measure-Object DedicatedUsage -Sum).Sum, [double]($mine | Measure-Object SharedUsage -Sum).Sum)
    for ($i = 0; $i -lt 6; $i++) { $sum[$i] += $v[$i] }
    $name = ($all | Where-Object { $_.ProcessId -eq $m.IDProcess } | Select-Object -First 1).Name
    $cells = @($v | ForEach-Object { Mb $_ })
    if ($null -eq $gpu) { $cells[4] = $cells[5] = 'none' }
    Say ('{0,-26} {1,7} {2,9} {3,11} {4,10} {5,9} {6,14} {7,11}' -f $name, $m.IDProcess, $cells[0], $cells[1], $cells[2], $cells[3], $cells[4], $cells[5])
}
$cells = @($sum | ForEach-Object { Mb $_ })
if ($null -eq $gpu) { $cells[4] = $cells[5] = 'none' }
Say ('{0,-26} {1,7} {2,9} {3,11} {4,10} {5,9} {6,14} {7,11}' -f 'all', '', $cells[0], $cells[1], $cells[2], $cells[3], $cells[4], $cells[5])
foreach ($m in $memory) {
    $program = $all | Where-Object { $_.ProcessId -eq $m.IDProcess } | Select-Object -First 1
    if ($program.Name -notlike 'ember-*') { continue }
    Say ''
    $version = ''
    try { $version = (Get-Item -LiteralPath $program.ExecutablePath).VersionInfo.ProductVersion } catch { }
    Say "$($program.Name) $($m.IDProcess) $version"
    Say ([EmberMemory]::Map([int]$m.IDProcess).TrimEnd())
}

$text = ($lines -join "`r`n") + "`r`n"
$file = $env:EMBER_MEMORY_OUT
if (-not $file) {
    $name = "Ember-memory-$(Get-Date -Format 'yyyyMMdd-HHmmss').txt"
    $file = Join-Path (Split-Path -Parent $env:EMBER_MEMORY_FILE) $name
}
try { [IO.File]::WriteAllText($file, $text, (New-Object Text.UTF8Encoding $true)) }
catch {
    $file = Join-Path ([Environment]::GetFolderPath('Desktop')) (Split-Path -Leaf $file)
    [IO.File]::WriteAllText($file, $text, (New-Object Text.UTF8Encoding $true))
}
Write-Host ''
Write-Host "끝났습니다. 결과 파일: $file"
