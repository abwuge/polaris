#!/usr/bin/env python3
"""Sample Polaris processes without dependencies or command-line/credential capture.

macOS uses proc_pid_rusage (rusage_info_v4); Linux uses /proc. CPU and I/O are
cumulative process counters, not SSD NAND writes. Short-lived child processes
between samples are not observed. Antigravity's existing language server is
reported separately because it may serve other work. On macOS, polaris_webkit
is a separate scope for WebKit XPCs sharing both coalitions with the desktop
app. Missing or unrecognized coalition information is never a positive match.
"""
import argparse
import ctypes
import json
import os
from pathlib import Path
import subprocess
import sys
import time

FIELDS = """user_time system_time pkg_idle_wkups interrupt_wkups pageins wired_size
resident_size phys_footprint proc_start_abstime proc_exit_abstime child_user_time
child_system_time child_pkg_idle_wkups child_interrupt_wkups child_pageins
child_elapsed_abstime diskio_bytesread diskio_byteswritten cpu_time_qos_default
cpu_time_qos_maintenance cpu_time_qos_background cpu_time_qos_utility
cpu_time_qos_legacy cpu_time_qos_user_initiated cpu_time_qos_user_interactive
billed_system_time serviced_system_time logical_writes lifetime_max_phys_footprint
instructions cycles billed_energy serviced_energy interval_max_phys_footprint
runnable_time""".split()


class RusageV4(ctypes.Structure):
    _fields_ = [("uuid", ctypes.c_ubyte * 16)] + [(name, ctypes.c_uint64) for name in FIELDS]


def usage(pid):
    if sys.platform == "darwin":
        result = RusageV4()
        if LIBPROC.proc_pid_rusage(pid, 4, ctypes.byref(result)):
            return {"unavailable_errno": ctypes.get_errno()}
        return {
            "cpu_s": (result.user_time + result.system_time) * TIMEBASE / 1e9,
            "resident_bytes": result.resident_size,
            "footprint_bytes": result.phys_footprint,
            "peak_footprint_bytes": result.lifetime_max_phys_footprint,
            "read_bytes": result.diskio_bytesread,
            "write_bytes": result.diskio_byteswritten,
            "logical_write_bytes": result.logical_writes,
            "wakeups": result.pkg_idle_wkups,
            "started": result.proc_start_abstime,
        }
    base = Path("/proc") / str(pid)
    fields = base.joinpath("stat").read_text().rsplit(")", 1)[1].split()
    io = dict(line.split(":") for line in base.joinpath("io").read_text().splitlines())
    return {
        "cpu_s": (int(fields[11]) + int(fields[12])) / os.sysconf("SC_CLK_TCK"),
        "resident_bytes": int(fields[21]) * os.sysconf("SC_PAGE_SIZE"),
        "read_bytes": int(io["read_bytes"]),
        "write_bytes": int(io["write_bytes"]),
        "logical_write_bytes": int(io["wchar"]),
        "started": int(fields[19]),
    }


def coalition_ids(pid):
    # XNU bsd/sys/proc_info_private.h defines PROC_PIDCOALITIONINFO (20):
    # resource and jetsam IDs (mach/coalition.h), then three reserved u64s.
    # This private flavor can be unavailable even when libproc is present.
    info = (ctypes.c_uint64 * 5)()
    size = ctypes.sizeof(info)
    if LIBPROC.proc_pidinfo(pid, 20, 0, ctypes.byref(info), size) != size:
        return None
    if info[0] and info[1]:
        return info[0], info[1]
    return None


def webkit_processes(processes):
    # XPCs have launchd, not the webview host, as their parent. Only use
    # a launchd-started app as anchor; a CLI can share its shell's coalition.
    anchors = {}
    for pid, (parent, path) in processes.items():
        if parent == 1 and path.endswith(".app/Contents/MacOS/polaris-ui"):
            ids = coalition_ids(pid)
            if ids:
                anchors[ids] = pid
    matched = {}
    counts = {"ui_anchors": len(anchors), "matched": 0, "other": 0, "unattributed": 0}
    for pid, (parent, path) in processes.items():
        if not (path.startswith("/System/Library/Frameworks/WebKit.framework/")
                and "/XPCServices/" in path):
            continue
        ids = coalition_ids(pid) if anchors else None
        if ids is None:
            counts["unattributed"] += 1
        elif ids not in anchors:
            counts["other"] += 1
        else:
            matched[pid] = {
                "ppid": parent,
                "ui_pid": anchors[ids],
                "resource_coalition_id": ids[0],
                "jetsam_coalition_id": ids[1],
            }
            counts["matched"] += 1
    return matched, counts


def sample(data):
    state = json.loads(data.joinpath("server.json").read_text())
    server = int(state["pid"])
    lines = subprocess.check_output(["ps", "-axo", "pid=,ppid=,comm="], text=True).splitlines()
    processes = {}
    for line in lines:
        pid, ppid, name = line.strip().split(None, 2)
        processes[int(pid)] = (int(ppid), name)
    selected = {server}
    changed = True
    while changed:
        children = {pid for pid, (parent, _) in processes.items() if parent in selected}
        changed = bool(children - selected)
        selected |= children
    records = []
    webkit, extra = {}, {}
    if sys.platform == "darwin":
        webkit, extra["webkit_attribution"] = webkit_processes(processes)
    for pid, (_, name) in processes.items():
        if pid in webkit:
            scope = "polaris_webkit"
        elif "Antigravity.app/" in name and name.endswith("/language_server"):
            scope = "shared_antigravity"
        elif pid in selected or name.endswith("/polaris-ui"):
            scope = "polaris"
        else:
            continue
        try:
            records.append({
                "pid": pid,
                "name": Path(name).name,
                "executable": name,
                "scope": scope,
                **webkit.get(pid, {}),
                **usage(pid),
            })
        except (OSError, ValueError, ProcessLookupError):
            continue
    files = {}
    for name in ("polaris.db", "polaris.db-wal", "polaris.db-shm"):
        path = data / name
        files[name] = path.stat().st_size if path.exists() else 0
    return {"time": time.time(), "server_pid": server, "processes": records, "files": files, "cpu_timebase": TIMEBASE if sys.platform == "darwin" else 1, **extra}


def normalized(sample, identities):
    """Keep process continuity within this run without saving native identity."""
    fields=('scope','cpu_s','footprint_bytes','read_bytes','write_bytes','logical_write_bytes')
    processes=[]
    for p in sample['processes']:
        if p['scope'] not in {'polaris','polaris_webkit'} or 'started' not in p:
            continue
        identity=(p['pid'],p['started'])
        row={k:p[k] for k in fields if k in p}
        # Preserve the input shape for the same reducer; pid is now a local
        # ordinal and started is never the native process-start counter.
        row.update(pid=identities.setdefault(identity,len(identities)+1),started=0)
        processes.append(row)
    files={k:sample['files'][k] for k in ('polaris.db','polaris.db-wal','polaris.db-shm') if k in sample['files']}
    return {'time':sample['time'],'processes':processes,'files':files}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--data-dir", type=Path, default=Path.home() / ".polaris")
    parser.add_argument("--seconds", type=float, default=120)
    parser.add_argument("--interval", type=float, default=5)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--normalized", action="store_true", help="write counters without native PIDs, paths or start timestamps")
    args = parser.parse_args()
    if args.seconds < 0 or args.interval <= 0:
        parser.error("seconds must be nonnegative; interval must be positive")
    args.out.parent.mkdir(parents=True, exist_ok=True)
    until = time.monotonic() + args.seconds
    identities = {}
    if args.normalized:
        os.umask(0o077)
    with args.out.open("x" if args.normalized else "w") as output:
        while True:
            row = sample(args.data_dir)
            output.write(json.dumps(normalized(row, identities) if args.normalized else row) + "\n")
            output.flush()
            remaining = until - time.monotonic()
            if remaining <= 0:
                break
            time.sleep(min(args.interval, remaining))
    print("Wrote normalized resource samples." if args.normalized else args.out)


if sys.platform == "darwin":
    class MachTimebase(ctypes.Structure):
        _fields_ = [("numer", ctypes.c_uint32), ("denom", ctypes.c_uint32)]
    _timebase = MachTimebase()
    ctypes.CDLL("/usr/lib/libSystem.B.dylib").mach_timebase_info(ctypes.byref(_timebase))
    TIMEBASE = _timebase.numer / _timebase.denom
    LIBPROC = ctypes.CDLL("/usr/lib/libproc.dylib", use_errno=True)
    LIBPROC.proc_pidinfo.argtypes = [ctypes.c_int, ctypes.c_int, ctypes.c_uint64, ctypes.c_void_p, ctypes.c_int]
    LIBPROC.proc_pidinfo.restype = ctypes.c_int
    LIBPROC.proc_pid_rusage.argtypes = [ctypes.c_int, ctypes.c_int, ctypes.c_void_p]
    LIBPROC.proc_pid_rusage.restype = ctypes.c_int
if __name__ == "__main__":
    main()
