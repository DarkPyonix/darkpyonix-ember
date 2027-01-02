"""Memory of an application and every process it started (SPEC NFR-L1).

Five values per process, in MiB, always read and printed together. None of them alone says what an
application costs, so the verdict uses the largest:

  ws          working set: every page in RAM, shared pages in full
  private_ws  the pages in RAM that no other process can use
  private     private bytes: what the process may keep, in RAM or not (commit on Windows)
  shared      ws minus private_ws
  gpu_dedicated, gpu_shared   graphics memory (Windows only)

A value the system does not give is None, printed as `none`, and never counted as 0. On macOS
`private` is the physical footprint. Nothing here changes the memory of a process.
"""
import json
import platform
import re
import subprocess

VALUES = ("ws", "private_ws", "private", "shared", "gpu_dedicated", "gpu_shared")
MIB = 1048576

# One PowerShell process for everything, so all values are of one moment.
WINDOWS_QUERY = r"""
$ErrorActionPreference = 'Stop'
$p = @(Get-CimInstance Win32_Process | ForEach-Object { @{ pid = $_.ProcessId; ppid = $_.ParentProcessId; name = $_.Name;
  helper = [bool]($_.CommandLine -like '*--vscode-window*'); born = if ($_.CreationDate) { $_.CreationDate.Ticks } else { 0 } } })
$m = @(Get-CimInstance Win32_PerfRawData_PerfProc_Process | ForEach-Object { @{ pid = $_.IDProcess; ws = $_.WorkingSet;
  private_ws = $_.WorkingSetPrivate; private = $_.PrivateBytes } })
$g = $null
try { $g = @(Get-CimInstance Win32_PerfRawData_GPUPerformanceCounters_GPUProcessMemory | ForEach-Object { @{ name = $_.Name;
  dedicated = $_.DedicatedUsage; shared = $_.SharedUsage } }) } catch { }
@{ processes = $p; memory = $m; gpu = $g } | ConvertTo-Json -Depth 4 -Compress
"""


def run(argv):
    return subprocess.run(argv, capture_output=True, text=True, check=True).stdout


def from_windows(answer):
    """{pid: process} from the JSON of WINDOWS_QUERY."""
    out = {}
    for p in answer["processes"]:
        out[p["pid"]] = dict(pid=p["pid"], ppid=p["ppid"], name=p["name"], helper=p["helper"], born=p["born"],
                             **dict.fromkeys(VALUES))
    for m in answer["memory"]:
        process = out.get(m["pid"])
        if process is None or not m["pid"]:
            continue
        ws, private_ws = int(m["ws"]) / MIB, int(m["private_ws"]) / MIB
        process.update(ws=ws, private_ws=private_ws, private=int(m["private"]) / MIB, shared=ws - private_ws)
    # A machine without these counters answers nothing. A process with no row uses no graphics memory.
    if answer.get("gpu"):
        for process in out.values():
            process.update(gpu_dedicated=0.0, gpu_shared=0.0)
        for g in answer["gpu"]:
            m = re.match(r"pid_(\d+)_", g["name"])
            process = out.get(int(m.group(1))) if m else None
            if process:
                # One row per graphics adapter.
                process["gpu_dedicated"] += int(g["dedicated"]) / MIB
                process["gpu_shared"] += int(g["shared"]) / MIB
    return out


def parse_footprint(text):
    """MiB from the `Physical footprint:` line of `vmmap --summary` (K, M or G units)."""
    m = re.search(r"^Physical footprint:\s+([\d.]+)\s*([KMG])B?\b", text, re.M)
    if not m:
        raise ValueError("no 'Physical footprint' line in the vmmap output")
    return float(m.group(1)) * {"K": 1 / 1024, "M": 1.0, "G": 1024.0}[m.group(2)]


def parse_smaps_rollup(text):
    """The values of /proc/<pid>/smaps_rollup text, and `pss`."""
    def field(name):
        m = re.search(r"^%s:\s+(\d+)\s+kB" % name, text, re.M)
        if not m:
            raise ValueError("no %s line in smaps_rollup" % name)
        return int(m.group(1)) / 1024
    ws, private_ws = field("Rss"), field("Private_Clean") + field("Private_Dirty")
    return dict(ws=ws, private_ws=private_ws, private=field("Private_Dirty") + field("Swap"),
                shared=ws - private_ws, pss=field("Pss"))


def parse_ps(text):
    """{pid: process} from `ps -axo pid=,ppid=,rss=,args=`. `args` are read for the helper's flag only."""
    out = {}
    for line in text.splitlines():
        pid, ppid, rss, args = line.split(None, 3)
        # The program's name alone: the folder may hold spaces, and the arguments may hold anything.
        name = args.split(" -")[0].rsplit("/", 1)[-1].split(" ")[0]
        out[int(pid)] = dict(pid=int(pid), ppid=int(ppid), name=name, born=0,
                             helper="--vscode-window" in args, **dict.fromkeys(VALUES))
        out[int(pid)]["ws"] = int(rss) / 1024
    return out


def belongs(process, processes, roots):
    """The root (a key of `roots`) that `process` comes from, and the part it counts to; None for others."""
    chain = [process]
    while chain[-1]["pid"] not in roots:
        parent = processes.get(chain[-1]["ppid"])
        # A parent that is younger took the number of one that ended.
        if parent is None or parent in chain or parent["born"] > chain[-1]["born"]:
            return None
        chain.append(parent)
    part = roots[chain[-1]["pid"]]
    for p in reversed(chain):
        if p["helper"] or p["name"].startswith("ember-ide-webview"):
            part = "vscode"
        elif p["name"].startswith("ember-web-window"):
            part = "web"
    return part


def read_all(system=None):
    system = system or platform.system()
    if system == "Windows":
        return from_windows(json.loads(run(["powershell", "-NoProfile", "-NonInteractive", "-Command", WINDOWS_QUERY])))
    return parse_ps(run(["ps", "-axo", "pid=,ppid=,rss=,args="]))


def tree(roots, system=None):
    """Every process that comes from `roots` ({pid: part}), each with its `part` and its values."""
    system = system or platform.system()
    processes = read_all(system)
    found = []
    for process in processes.values():
        part = belongs(process, processes, roots)
        if part is None:
            continue
        if system == "Darwin":
            process["private"] = parse_footprint(run(["vmmap", "--summary", str(process["pid"])]))
        elif system == "Linux":
            with open("/proc/%d/smaps_rollup" % process["pid"]) as f:
                process.update(parse_smaps_rollup(f.read()))
        found.append(dict(process, part=part))
    missing = set(roots) - {p["pid"] for p in found}
    if missing:
        raise RuntimeError("no memory values for process %s" % sorted(missing))
    for p in found:
        if p["ws"] is None:
            raise RuntimeError("no memory values for %s (%d)" % (p["name"], p["pid"]))
    return found


def total(processes):
    """The sum of each value. One process without a value leaves the sum without it."""
    return {v: None if any(p[v] is None for p in processes) else sum(p[v] for p in processes) for v in VALUES}


def parts(processes):
    """The totals per part, in the order app, server, vscode, web."""
    return {name: total([p for p in processes if p["part"] == name])
            for name in ("app", "server", "vscode", "web") if any(p["part"] == name for p in processes)}


def largest(values):
    """(name, MiB) of the value that counts: the largest."""
    return max(((k, v) for k, v in values.items() if v is not None), key=lambda kv: kv[1])


def show(values):
    return " ".join("%s=%s" % (v, "none" if values[v] is None else "%.1f" % values[v]) for v in VALUES)
