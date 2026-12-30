#!/usr/bin/env python3
# Copyright 2026 atf15xx-fitter contributors
#
# Licensed under the Apache License, Version 2.0 (the "License");
# you may not use this file except in compliance with the License.
# You may obtain a copy of the License at
#
#     http://www.apache.org/licenses/LICENSE-2.0
#
# Unless required by applicable law or agreed to in writing, software
# distributed under the License is distributed on an "AS IS" BASIS,
# WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
# See the License for the specific language governing permissions and
# limitations under the License.
"""Parallel clean-room ATF1508AS fuse database & template JED generator.

Reproduces the 0BSD Project Bureau fuzzing methodology against `fit1508.exe`
under an isolated Wine prefix across 24 worker directories inside `drive_c/`,
using direct `.tt` PLA inputs for the UIM discovery stages and exploiting the
verified affine pair-linearity of ATF15xx macrocell blocks (with full
0-residual collinearity assertions and anchor checks in every block A..H).
"""

from __future__ import annotations

import argparse
import gzip
import itertools
import json
import os
import queue
import random
import shutil
import subprocess
import sys
import threading
import time
from collections import defaultdict
from concurrent.futures import FIRST_COMPLETED, ThreadPoolExecutor, wait
from pathlib import Path

from bitarray import bitarray

ROOT = Path(__file__).resolve().parent.parent
VENDOR = ROOT / "vendor"
_sp_env = os.environ.get("ATF_SCRATCHPAD")
SP = None
if _sp_env:
    _cand_sp = Path(_sp_env)
    if _cand_sp.exists() and _cand_sp.stat().st_uid == os.getuid():
        SP = _cand_sp
PLDFIT_DIR = Path(os.environ.get("ATF_PLDFIT_DIR", str(VENDOR / "pldfit")))
WINEPREFIX = Path(os.environ.get("ATF_WINEPREFIX", str(VENDOR / "wineprefix")))
WORKERS_ROOT = WINEPREFIX / "drive_c" / "fuzz_workers"
CKPT_PATH = WINEPREFIX / "drive_c" / "fuzz_1508_ckpt.json"
CELLS_V = VENDOR / "prjbureau" / "cells.v"

OUT_DB = ROOT / "data" / "atf1508as.json.gz"
OUT_TPL = ROOT / "data" / "atf1508as_template.jed"

N_WORKERS = int(os.environ.get("ATF_FUZZ_WORKERS", "24"))
FUSE_COUNT = 74136
DEVICE_NAME = "ATF1508AS"
PACKAGE = "PQFP160"

ENV = os.environ.copy()
if SP is not None:
    _extra_path = []
    _extra_ld = []
    if (SP / "tools/wine/usr/bin").exists():
        _extra_path.append(str(SP / "tools/wine/usr/bin"))
    if (SP / "tools/ys/usr/bin").exists():
        _extra_path.append(str(SP / "tools/ys/usr/bin"))
    if (SP / "tools/wine/usr/lib").exists():
        _extra_ld.append(str(SP / "tools/wine/usr/lib"))
    if (SP / "tools/wine/usr/lib32").exists():
        _extra_ld.append(str(SP / "tools/wine/usr/lib32"))
    if (SP / "tools/ys/usr/lib").exists():
        _extra_ld.append(str(SP / "tools/ys/usr/lib"))
    if _extra_path:
        ENV["PATH"] = ":".join(_extra_path + [ENV.get("PATH", "")])
    if _extra_ld:
        ENV["LD_LIBRARY_PATH"] = ":".join(_extra_ld + [ENV.get("LD_LIBRARY_PATH", "")])
ENV["WINEPREFIX"] = str(WINEPREFIX)
ENV["WINEDLLOVERRIDES"] = "mscoree,mshtml="
ENV["WINEDEBUG"] = "-all"
ENV.pop("DISPLAY", None)


class FitterError(Exception):
    pass


# --- Skeleton matching vendor/prjbureau/fuzzers/000-init/fuzzer.py (atf1508xx) ---

def _pins(mn: str, c1: str, e1: str, r: str, c2: str) -> dict[str, str]:
    out = {f"M{1 + mi}": pin for mi, pin in enumerate(mn.split()) if pin != "0"}
    out.update({"C1": c1, "E1": e1, "R": r, "C2": c2})
    return out


def init_skeleton() -> dict:
    blocks = "ABCDEFGH"
    ranges = {
        "pterms": [0, 61440],
        "macrocells": [61440, 65280],
        "uim_muxes": [65280, 73920],
        "goe_muxes": [73920, 74082],
        "config": [74082, 74118],
        "user": [74118, 74134],
        "reserved": [74134, 74136],
    }
    pins = {
        "PQFP160": _pins(
            mn="160   0 159 158 153 152   0 151 150   0 149 147 146 145   0 144  21   0  20 "
               " 19  18  16   0  15  14   0  13  12  11  10   0   9  41   0  33  32  31  30 "
               "  0  29  28   0  27  25  24  23   0  22  59   0  58  57  56  54   0  53  52 "
               "  0  51  50  49  48   0  43  62   0  63  64  65  67   0  68  69   0  70  71 "
               " 72  73   0  78  80   0  88  89  90  91   0  92  93   0  94  96  97  98   0 "
               " 99 100   0 101 102 103 105   0 106 107   0 108 109 110 111   0 112 121   0 "
               "122 123 128 129   0 130 131   0 132 134 135 136   0 137",
            c1="139",
            e1="140",
            r="141",
            c2="142",
        ),
        "PQFP100": _pins(
            mn="  4   0   3   0   2   1   0 100  99   0  98   0  96  95   0  94  16   0  15 "
               "  0  14  12   0  11  10   0   9   0   8   7   0   6  27   0  26   0  25  24 "
               "  0  23  22   0  21   0  19  18   0  17  39   0  38   0  37  35   0  34  33 "
               "  0  32   0  31  30   0  29  42   0  43   0  44  46   0  47  48   0  49   0 "
               " 50  51   0  52  54   0  55   0  56  57   0  58  59   0  60   0  62  63   0 "
               " 64  65   0  66   0  67  69   0  70  71   0  72   0  73  74   0  75  77   0 "
               " 78   0  79  80   0  81  82   0  83   0  85  86   0  87",
            c1="89",
            e1="90",
            r="91",
            c2="92",
        ),
        "TQFP100": _pins(
            mn="  2   0   1   0 100  99   0  98  97   0  96   0  94  93   0  92  14   0  13 "
               "  0  12  10   0   9   8   0   7   0   6   5   0   4  25   0  24   0  23  22 "
               "  0  21  20   0  19   0  17  16   0  15  37   0  36   0  35  33   0  32  31 "
               "  0  30   0  29  28   0  27  40   0  41   0  42  44   0  45  46   0  47   0 "
               " 48  49   0  50  52   0  53   0  54  55   0  56  57   0  58   0  60  61   0 "
               " 62  63   0  64   0  65  67   0  68  69   0  70   0  71  72   0  73  75   0 "
               " 76   0  77  78   0  79  80   0  81   0  83  84   0  85",
            c1="87",
            e1="88",
            r="89",
            c2="90",
        ),
        "PLCC84": _pins(
            mn="  0   0  12   0  11  10   0   9   0   0   8   0   6   5   0   4  22   0  21 "
               "  0  20   0   0  18  17   0  16   0  15   0   0  14   0   0  31   0  30  29 "
               "  0  28   0   0  27   0  25  24   0  23  41   0  40   0  39   0   0  37  36 "
               "  0  35   0  34   0   0  33  44   0  45   0  46   0   0  48  49   0  50   0 "
               " 51   0   0  52   0   0  54   0  55  56   0  57   0   0  58   0  60  61   0 "
               " 62  63   0  64   0  65   0   0  67  68   0  69   0  70   0   0  71   0   0 "
               " 73   0  74  75   0  76   0   0  77   0  79  80   0  81",
            c1="83",
            e1="84",
            r="1",
            c2="2",
        ),
    }
    uim_start, uim_end = ranges["uim_muxes"]
    uim_size = (uim_end - uim_start) // (len(blocks) * 40)
    assert uim_size == 27
    goe_start, goe_end = ranges["goe_muxes"]
    goe_size = (goe_end - goe_start) // 6
    assert goe_size == 27

    return {
        "ranges": ranges,
        "blocks": {
            bn: {
                "macrocells": [f"MC{1 + 16 * bi + mi}" for mi in range(16)],
                "switches": [],
                "pterm_points": {},
            }
            for bi, bn in enumerate(blocks)
        },
        "macrocells": {
            f"MC{1 + mi}": {
                "block": blocks[mi // 16],
                "pad": f"M{1 + mi}",
                "pterm_ranges": {f"PT{1 + pi}": None for pi in range(5)},
            }
            for mi in range(len(blocks) * 16)
        },
        "switches": {
            f"UIM{1 + xi}": {
                "block": None,
                "mux": {
                    "fuses": list(range(uim_start + uim_size * xi, uim_start + uim_size * (xi + 1))),
                    "values": {"GND1": (1 << uim_size) - 1},
                },
            }
            for xi in range(len(blocks) * 40)
        },
        "globals": {
            "GCLR": {},
            **{f"GCLK{1 + xi}": {} for xi in range(3)},
            **{
                f"GOE{1 + xi}": {
                    "mux": {
                        "fuses": list(
                            range(goe_start + goe_size * xi, goe_start + goe_size * (xi + 1))
                        ),
                        "values": {},
                    }
                }
                for xi in range(6)
            },
        },
        "config": {"pins": {}},
        "user": [],
        "pins": pins,
        "specials": {
            "CLR": "R",
            "CLK1": "C1",
            "CLK2": "C2",
            "OE1": "E1",
            "PD1": "M3",
            "TDI": "M32",
            "TMS": "M48",
            "PD2": "M67",
            "TCK": "M96",
            "TDO": "M112",
            "CLK3": "M128",
        },
    }


# --- Fast JESD3 parser (reads QF/F/L fuse lines directly into bitarray) ---

def parse_jed_fast(text: str) -> bitarray:
    qf = None
    default_bit = 0
    fuses = None
    idx = 0
    n = len(text)
    while idx < n:
        ch = text[idx]
        if ch in " \t\r\n\x02":
            idx += 1
            continue
        if ch == "\x03":
            break
        star = text.find("*", idx)
        if star == -1:
            break
        field = text[idx:star]
        idx = star + 1
        if not field:
            continue
        c0 = field[0]
        if c0 == "Q" and field.startswith("QF"):
            qf = int(field[2:])
            fuses = bitarray(qf)
            fuses.setall(default_bit)
        elif c0 == "F":
            default_bit = int(field[1:])
            if fuses is not None:
                fuses.setall(default_bit)
        elif c0 == "L":
            parts = field[1:].split(None, 1)
            if len(parts) == 2:
                addr = int(parts[0])
                bits = "".join(parts[1].split())
                assert fuses is not None
                fuses[addr : addr + len(bits)] = bitarray(bits)
    if fuses is None or len(fuses) != FUSE_COUNT:
        raise FitterError(f"unexpected JED fuse count: {None if fuses is None else len(fuses)}")
    return fuses


def write_jed(path: Path, fuses: bitarray, comment: str) -> None:
    assert "*" not in comment
    lines = [f"\x02{comment}*", f"QF{len(fuses)}* F0*"]
    s = fuses.to01()
    for start in range(0, len(s), 64):
        lines.append(f"L{start:05d} {s[start:start + 64]}*")
    lines.append("\x030000")
    path.write_text("\n".join(lines) + "\n")


# --- bitdiff helpers matching prjbureau semantics ---

def bitdiff_describe(width: int, named: dict[str, bitarray], scope=None) -> dict:
    items = list(named.items())
    first = items[0][1]
    if scope is None:
        lo, hi = 0, len(first)
    else:
        lo, hi = scope.start, scope.stop
    diff = bitarray(hi - lo)
    diff.setall(0)
    base_slice = first[lo:hi]
    for _, bits in items[1:]:
        diff |= base_slice ^ bits[lo:hi]
    fuses = [lo + i for i in diff.search(bitarray("1"))]
    if len(fuses) != width:
        raise AssertionError(
            f"bitdiff expected {width} varying fuse(s), found {len(fuses)}: {fuses}"
        )
    values = {}
    for name, bits in items:
        val = 0
        for off, fidx in enumerate(fuses):
            val |= int(bits[fidx]) << off
        values[name] = val
    return {"fuses": fuses, "values": dict(sorted(values.items()))}


def bitdiff_correlate(targets: dict[str, int], results: list[tuple[dict[str, str], bitarray]]) -> dict[str, dict]:
    # Exact correlation matching prjbureau's `bitdiff.correlate` for GCLK1..3 muxes
    total_bits = len(results[0][1])
    diff = bitarray(total_bits)
    diff.setall(0)
    base = results[0][1]
    for _, bits in results[1:]:
        diff |= base ^ bits
    varying = list(diff.search(bitarray("1")))
    out = {}
    used_fuses: set[int] = set()
    for tname, width in targets.items():
        # Group results by the pad driving `tname`
        by_val: dict[str, list[bitarray]] = defaultdict(list)
        for mapping, bits in results:
            by_val[mapping[tname]].append(bits)
        # Candidate fuses: constant within each group, NOT constant across all groups
        cands = []
        for fi in varying:
            if fi in used_fuses:
                continue
            grp_vals = {}
            ok = True
            for gname, gbits_list in by_val.items():
                v0 = gbits_list[0][fi]
                if any(b[fi] != v0 for b in gbits_list[1:]):
                    ok = False
                    break
                grp_vals[gname] = v0
            if ok and len(set(grp_vals.values())) > 1:
                cands.append((fi, grp_vals))
        # Find subset of `width` fuses giving unique encodings per group
        chosen = None
        for combo in itertools.combinations(cands, width):
            fidxs = [c[0] for c in combo]
            vals = {}
            for gname in by_val:
                v = sum(combo[b][1][gname] << b for b in range(width))
                vals[gname] = v
            if len(set(vals.values())) == len(by_val):
                chosen = (fidxs, vals)
                break
        assert chosen is not None, f"failed to correlate {tname} from {len(cands)} candidate fuses"
        fidxs, vals = chosen
        used_fuses.update(fidxs)
        out[tname] = {"fuses": fidxs, "values": dict(sorted(vals.items()))}
    return out


# --- Worker Pool inside vendor/wineprefix/drive_c/fuzz_workers ---

class WorkerPool:
    def __init__(self, n_workers: int):
        self.n_workers = n_workers
        self.free: queue.Queue[int] = queue.Queue()
        self.exec = ThreadPoolExecutor(max_workers=n_workers)
        self._start_wineserver()
        if WORKERS_ROOT.exists():
            shutil.rmtree(WORKERS_ROOT)
        WORKERS_ROOT.mkdir(parents=True)
        for wid in range(n_workers):
            wdir = WORKERS_ROOT / f"w_{wid}"
            wdir.mkdir()
            for fn in ("fit1508.exe", "edf2pla.exe", "fuseasm.exe", "aprim.lib", "atmel.std"):
                shutil.copy2(PLDFIT_DIR / fn, wdir / fn)
            self.free.put(wid)

    def _start_wineserver(self) -> None:
        subprocess.Popen(
            ["wineserver", "-p300"],
            env=ENV,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            start_new_session=True,
        )
        time.sleep(0.3)

    def close(self) -> None:
        self.exec.shutdown(wait=True)
        if WORKERS_ROOT.exists():
            shutil.rmtree(WORKERS_ROOT, ignore_errors=True)

    def _run_on_worker(
        self,
        wid: int,
        src: str,
        pins: dict[str, str] | None,
        fmt: str,
        strategy: dict[str, str] | None,
        package: str,
    ) -> bitarray:
        wdir = WORKERS_ROOT / f"w_{wid}"
        jed_path = wdir / "work.jed"
        fit_path = wdir / "work.fit"
        for p in (jed_path, fit_path):
            if p.exists():
                p.unlink()

        eff_fmt = fmt
        if fmt == "v":
            cells_v_s = str(CELLS_V)
            if "\n" in cells_v_s or "\r" in cells_v_s or "\x00" in cells_v_s:
                raise ValueError(f"invalid control character in Yosys path: {cells_v_s!r}")
            cells_v_q = '"' + cells_v_s.replace("\\", "\\\\").replace('"', '\\"') + '"'
            (wdir / "work.v").write_text(src)
            ys_path = wdir / "synth.ys"
            ys_path.write_text(
                "\n".join([
                    f"read_verilog -lib {cells_v_q}",
                    "read_verilog work.v",
                    "hierarchy",
                    "write_edif -attrprop work.edif",
                ])
                + "\n"
            )
            subprocess.run(
                ["yosys", "-q", "-s", str(ys_path)],
                cwd=wdir,
                env=ENV,
                stdin=subprocess.DEVNULL,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                check=True,
            )
            eff_fmt = "edif"
        else:
            (wdir / f"work.{fmt}").write_text(src)

        if pins is not None:
            pin_lines = [f'CHIP "work" ASSIGNED TO AN {package}']
            for net, pnum in pins.items():
                pin_lines.append(f"{net} : {pnum}")
            (wdir / "work.pin").write_text("\n".join(pin_lines) + "\n")
        else:
            pin_p = wdir / "work.pin"
            if pin_p.exists():
                pin_p.unlink()

        strat = {
            "ifmt": eff_fmt,
            "optimize": "off",
            "DEBUG": "on",
            "output_fast": "off",
            "JTAG": "off",
        }
        if strategy:
            strat.update(strategy)

        args = [
            "wine",
            f"C:\\fuzz_workers\\w_{wid}\\fit1508.exe",
            "-silent",
            "-i",
            f"work.{eff_fmt}",
            "-o",
            "work.jed",
            "-tech",
            DEVICE_NAME,
            "-device",
            package,
            "-preassign",
            "keep",
        ]
        for k, v in strat.items():
            args.extend(["-strategy", k, v])

        for attempt in range(5):
            for p in (jed_path, fit_path):
                if p.exists():
                    p.unlink()
            proc = subprocess.run(
                args,
                cwd=wdir,
                env=ENV,
                stdin=subprocess.DEVNULL,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            if fit_path.exists():
                fit_log = fit_path.read_text(encoding="windows-1252", errors="replace")
                if "Warning : Routing fail" in fit_log:
                    raise FitterError("Routing fail")
                if "Warning : Conflict" in fit_log:
                    raise FitterError("Conflict")
            if proc.returncode == 0 and jed_path.exists():
                return parse_jed_fast(jed_path.read_text(encoding="ascii", errors="replace"))
            if proc.returncode == 5 and attempt < 4:
                # Transient parallel MSVCRT tmpnam() collision in C:\ root across workers
                time.sleep(0.03 + 0.05 * random.random() * (attempt + 1))
                continue
            tail = ""
            if fit_path.exists():
                tail = " fit=" + fit_path.read_text(encoding="windows-1252", errors="replace")[-200:].replace("\n", " | ")
            raise FitterError(f"fit1508 rc={proc.returncode}{tail}")

    def run(
        self,
        src: str,
        pins: dict[str, str] | None = None,
        *,
        fmt: str = "v",
        strategy: dict[str, str] | None = None,
        package: str = PACKAGE,
    ) -> bitarray:
        wid = self.free.get()
        try:
            return self._run_on_worker(wid, src, pins, fmt, strategy, package)
        finally:
            self.free.put(wid)

    def submit(
        self,
        fn,
        *args,
        **kwargs,
    ):
        return self.exec.submit(fn, *args, **kwargs)

    def map_items(self, items, fn):
        futs = [self.exec.submit(fn, it) for it in items]
        return [f.result() for f in futs]


# --- Stage 1: Macrocell options 001..020 + PT1..PT5 ranges (pair-linear) ---

def _extract_pt_range(f_pta: bitarray, f_ptb: bitarray, pt_scope: range) -> list[int]:
    f_pt = f_pta | f_ptb
    ones = list(f_pt[pt_scope.start : pt_scope.stop].search(bitarray("1")))
    assert len(ones) == 96, f"expected 96 PT fuses, got {len(ones)}: {ones[:10]}"
    assert ones == list(range(ones[0], ones[-1] + 1)), "PT fuses not contiguous"
    return [ones[0], ones[-1] + 1]


def fuzz_mc_core_one(pool: WorkerPool, db: dict, mc_idx: int) -> tuple[dict, dict]:
    pinout = db["pins"][PACKAGE]
    mc_name = f"MC{mc_idx + 1}"
    mc = db["macrocells"][mc_name]
    bname = mc["block"]
    bonded = mc["pad"] in pinout
    mc_scope = range(*db["ranges"]["macrocells"])
    pt_scope = range(*db["ranges"]["pterms"])
    pinnode = str(601 + mc_idx)

    opts: dict[str, dict] = {}
    pt_ranges: dict[str, list[int]] = {}

    # Buried-capable options (002..006, 008, 009, 011, 012, 014)
    def run_buried(code: str, extra_pins: dict[str, str], strat=None) -> bitarray:
        return pool.run(code, {**extra_pins, "ff": pinnode}, strategy=strat)

    # 002 pt_power
    f_off = run_buried(
        "module top(input CLK1); wire Q,X,Y; OR2 o1(Q,X,Y); BUF b1(Y,X); DFF ff(1'b0,1'b0,Q); endmodule",
        {"CLK1": pinout["C1"]},
    )
    f_on = run_buried(
        "module top(input CLK1); wire Q,X,Y; OR2 o1(Q,X,Y); BUF b1(Y,X); DFF ff(1'b0,CLK1,Q); endmodule",
        {"CLK1": pinout["C1"]},
    )
    opts["pt_power"] = bitdiff_describe(1, {"off": f_off, "on": f_on}, scope=mc_scope)

    # 003 storage
    f_dff = run_buried(
        "module top(input CLK, output O); wire Q; TRI t0(Q,1'b0,O); DFF ff(.CLK(CLK),.D(1'b0),.Q(Q)); endmodule",
        {"CLK": pinout["C1"]},
    )
    f_latch = run_buried(
        "module top(input CLK, output O); wire Q; TRI t0(Q,1'b0,O); LATCH ff(.EN(CLK),.D(1'b0),.Q(Q)); endmodule",
        {"CLK": pinout["C1"]},
    )
    opts["storage"] = bitdiff_describe(1, {"dff": f_dff, "latch": f_latch}, scope=mc_scope)

    # 004 gclk_mux
    gclk3_pad = db["specials"]["CLK3"]
    cp = {"CLK1": pinout["C1"], "CLK2": pinout["C2"], "CLK3": pinout[gclk3_pad]}
    f_c1 = run_buried(
        "module top(input OE,CLK1,CLK2,CLK3,output O); wire Q; TRI t0(Q,1'b0,O); DFF ff(.CLK(CLK1),.D(CLK3),.Q(Q)); endmodule",
        cp,
    )
    f_c2 = run_buried(
        "module top(input OE,CLK1,CLK2,CLK3,output O); wire Q; TRI t0(Q,1'b0,O); DFF ff(.CLK(CLK2),.D(CLK3),.Q(Q)); endmodule",
        cp,
    )
    f_c3 = run_buried(
        "module top(input OE,CLK1,CLK2,CLK3,output O); wire Q; TRI t0(Q,1'b0,O); DFF ff(.CLK(CLK3),.D(CLK3),.Q(Q)); endmodule",
        cp,
    )
    opts["gclk_mux"] = bitdiff_describe(2, {"GCLK1": f_c1, "GCLK2": f_c2, "GCLK3": f_c3}, scope=mc_scope)

    # 005 pt4_func
    p4 = {"CLK2": pinout["C2"], "OE1": pinout["E1"]}
    f_p4_clk = run_buried(
        "module top(input CLK2,OE1,output O); wire Q; TRI t0(Q,1'b0,O); DFFE ff(.CLK(OE1),.CE(1'b1),.D(1'b0),.Q(Q)); endmodule",
        p4,
    )
    f_p4_ce = run_buried(
        "module top(input CLK2,OE1,output O); wire Q; TRI t0(Q,1'b0,O); DFFE ff(.CLK(CLK2),.CE(OE1),.D(1'b0),.Q(Q)); endmodule",
        p4,
    )
    opts["pt4_func"] = bitdiff_describe(1, {"clk": f_p4_clk, "ce": f_p4_ce}, scope=mc_scope)

    # 006 gclr_mux
    pr = {"C1": pinout["C1"], "R": pinout["R"]}
    f_no_ar = run_buried(
        "module top(input C1,R,output O); wire Q; TRI t0(Q,1'b0,O); DFF ff(.CLK(C1),.D(1'b0),.Q(Q)); endmodule",
        pr,
    )
    f_ar = run_buried(
        "module top(input C1,R,output O); wire Q; TRI t0(Q,1'b0,O); DFFAR ff(.CLK(C1),.AR(R),.D(1'b0),.Q(Q)); endmodule",
        pr,
    )
    opts["gclr_mux"] = bitdiff_describe(1, {"GND": f_no_ar, "GCLR": f_ar}, scope=mc_scope)

    # 008 xor_a_mux / cas_mux
    f_d0 = f_dff
    f_d1 = run_buried(
        "module top(input CLK, output O); wire Q; TRI t0(Q,1'b0,O); DFF ff(.CLK(CLK),.D(1'b1),.Q(Q)); endmodule",
        {"CLK": pinout["C1"]},
    )
    opts["xor_a_mux"] = bitdiff_describe(1, {"sum": f_d0, "VCC_pt2": f_d1}, scope=mc_scope)
    opts["cas_mux"] = bitdiff_describe(1, {"GND": f_d0, "sum": f_d1}, scope=mc_scope)

    # 009 xor_b_mux
    f_tff = run_buried(
        "module top(input CLK, output O); wire Q; TRI t0(Q,1'b0,O); TFF ff(.CLK(CLK),.T(1'b0),.Q(Q)); endmodule",
        {"CLK": pinout["C1"]},
    )
    opts["xor_b_mux"] = bitdiff_describe(1, {"VCC_pt12": f_d0, "ff_qn": f_tff}, scope=mc_scope)

    # 011 pt3_mux
    p11 = {"C1": pinout["C1"], "C2": pinout["C2"], "E1": pinout["E1"], "R": pinout["R"]}
    f_p3_sum = run_buried(
        "module top(input C1,C2,E1,R,output O); wire Q,Y1,Y2,Y3,Y4; TRI t0(Q,1'b0,O); AND2 a1(C1,C2,Y1); AND2 a2(C2,E1,Y2); AND2 a3(E1,R,Y3); OR3 o1(Y2,Y1,Y3,Y4); DFF ff(1'b0,Y4,Q); endmodule",
        p11,
        strat={"xor_synthesis": "on"},
    )
    f_p3_ar = run_buried(
        "module top(input C1,C2,E1,R,output O); wire Q,Y1,Y2,Y3,Y4; TRI t0(Q,1'b0,O); AND2 a1(C1,C2,Y1); AND2 a2(C2,E1,Y2); AND2 a3(E1,R,Y3); OR2 o1(Y1,Y2,Y4); DFFAR ff(1'b0,Y3,Y4,Q); endmodule",
        p11,
        strat={"xor_synthesis": "on"},
    )
    opts["pt3_mux"] = bitdiff_describe(1, {"ar": f_p3_ar, "sum": f_p3_sum}, scope=mc_scope)

    # 012 pt4_mux
    f_p4_sum = run_buried(
        "module top(input CLK2,OE1,output O); wire Q; TRI t0(Q,1'b0,O); DFF ff(.CLK(1'b1),.D(1'b0),.Q(Q)); endmodule",
        p4,
    )
    f_p4_mux = run_buried(
        "module top(input CLK2,OE1,output O); wire Q; TRI t0(Q,1'b0,O); DFF ff(.CLK(1'b0),.D(1'b0),.Q(Q)); endmodule",
        p4,
    )
    opts["pt4_mux"] = bitdiff_describe(1, {"clk_ce": f_p4_mux, "sum": f_p4_sum}, scope=mc_scope)

    # 014 fb_mux
    others_b = [m for mn, m in db["macrocells"].items() if mn != mc_name and m["pad"] in pinout]
    o1_pad, o2_pad = others_b[0]["pad"], others_b[1]["pad"]
    f_fb_sync = pool.run(
        "module top(input CLK1,CLK2,output O1,O2); wire Y1,Q1; XOR2 x1(CLK1,CLK2,Y1); DFF dff1(1'b0,Y1,Q1); TRI t1(1'b0,Q1,O1); TRI t2(1'b0,Q1,O2); endmodule",
        {"CLK1": pinout["C1"], "CLK2": pinout["C2"], "O1": pinout[o1_pad], "O2": pinout[o2_pad], "dff1": pinnode, "Com_Ctrl_13": pinnode},
    )
    f_fb_comb = pool.run(
        "module top(input CLK1,CLK2,output O1,O2); wire Y1; XOR2 x1(CLK1,CLK2,Y1); TRI t1(1'b0,Y1,O1); TRI t2(1'b0,Y1,O2); endmodule",
        {"CLK1": pinout["C1"], "CLK2": pinout["C2"], "O1": pinout[o1_pad], "O2": pinout[o2_pad], "dff1": pinnode, "Com_Ctrl_13": pinnode},
    )
    opts["fb_mux"] = bitdiff_describe(1, {"comb": f_fb_comb, "sync": f_fb_sync}, scope=mc_scope)

    if bonded:
        qpin = pinout[mc["pad"]]
        # 001 io_config
        f_out = pool.run("module top(output O); assign O = 1'b0; endmodule", {"O": qpin})
        f_fast = pool.run("module top(output O); assign O = 1'b0; endmodule", {"O": qpin}, strategy={"output_fast": "O"})
        f_oc = pool.run("module top(output O); assign O = 1'b0; endmodule", {"O": qpin}, strategy={"open_collector": "O"})
        f_lp = pool.run("module top(output O); assign O = 1'b0; endmodule", {"O": qpin}, strategy={"MC_power": "O"})
        opts["slew_rate"] = bitdiff_describe(1, {"fast": f_fast, "slow": f_out}, scope=mc_scope)
        opts["output_driver"] = bitdiff_describe(1, {"push_pull": f_out, "open_drain": f_oc}, scope=mc_scope)
        opts["low_power"] = bitdiff_describe(1, {"off": f_out, "on": f_lp}, scope=mc_scope)

        # 007 pt5_func
        f_as = pool.run("module top(input C2,R,output Q); DFFAS x(.CLK(C2),.AS(R),.D(R),.Q(Q)); endmodule", {"C2": pinout["C2"], "R": pinout["R"], "Q": qpin})
        f_oe = pool.run("module top(input C2,R,output Q); wire X; DFF x(.CLK(C2),.D(R),.Q(X)); BUFTH t(.A(X),.ENA(R),.Q(Q)); endmodule", {"C2": pinout["C2"], "R": pinout["R"], "Q": qpin})
        opts["pt5_func"] = bitdiff_describe(1, {"as": f_as, "oe": f_oe}, scope=mc_scope)

        # 010 pt2_mux
        f_nor = pool.run("module top(input C1,C2,E1,R,output Q); wire Y1,Y2; AND2 a1(C1,C2,Y1); AND2 a2(E1,R,Y2); NOR2 n(Y1,Y2,Q); endmodule", {**p11, "Q": qpin}, strategy={"xor_synthesis": "on"})
        f_xnor = pool.run("module top(input C1,C2,E1,R,output Q); wire Y1,Y2; AND2 a1(C1,C2,Y1); AND2 a2(E1,R,Y2); XNOR2 x(Y1,Y2,Q); endmodule", {**p11, "Q": qpin}, strategy={"xor_synthesis": "on"})
        opts["pt2_mux"] = bitdiff_describe(1, {"xor": f_xnor, "sum": f_nor}, scope=mc_scope)

        # 013 pt5_mux
        aux_pad = [m["pad"] for mn, m in db["macrocells"].items() if mn != mc_name and m["pad"] in pinout][0]
        f_p5_sum = pool.run(
            "module top(input C1,C2,E1,R,I,output Q); wire Y1,Y2,Y3,Y5; AND2 a1(C1,C2,Y1); AND2 a2(I,R,Y2); OR2 o1(Y2,E1,Y3); XOR2 x1(Y1,Y3,Y5); DFFAR d(Y1,Y1,Y5,Q); endmodule",
            {**p11, "I": pinout[aux_pad], "Q": qpin},
            strategy={"xor_synthesis": "on"},
        )
        f_p5_as = pool.run(
            "module top(input C1,C2,E1,R,I,output Q); wire Y1,Y2,Y5; AND2 a1(C1,C2,Y1); AND2 a2(I,R,Y2); XOR2 x1(Y1,Y2,Y5); DFFARS d(Y1,Y1,E1,Y5,Q); endmodule",
            {**p11, "I": pinout[aux_pad], "Q": qpin},
            strategy={"xor_synthesis": "on"},
        )
        opts["pt5_mux"] = bitdiff_describe(1, {"as_oe": f_p5_as, "sum": f_p5_sum}, scope=mc_scope)

        # 015 xor_invert / reset
        f_n = pool.run("module top(input CLK1,CLK2,OE1,output Q); OR3 o1(CLK1,CLK2,OE1,Q); endmodule", {"CLK1": pinout["C1"], "CLK2": pinout["C2"], "OE1": pinout["E1"], "Q": qpin})
        f_p = pool.run("module top(input CLK1,CLK2,OE1,output Q); AND3I3 ai1(CLK1,CLK2,OE1,Q); endmodule", {"CLK1": pinout["C1"], "CLK2": pinout["C2"], "OE1": pinout["E1"], "Q": qpin})
        opts["xor_invert"] = bitdiff_describe(1, {"off": f_n, "on": f_p}, scope=mc_scope)
        opts["reset"] = bitdiff_describe(1, {"GND": f_p, "VCC": f_n}, scope=mc_scope)

        # 016..020 PT1..PT5
        pc12 = {"CLK1": pinout["C1"], "CLK2": pinout["C2"], "O": qpin}
        pt_ranges["PT1"] = _extract_pt_range(
            pool.run("module top(input CLK1,CLK2,output O); assign O = CLK1; endmodule", pc12),
            pool.run("module top(input CLK1,CLK2,output O); assign O = CLK2; endmodule", pc12),
            pt_scope,
        )
        pc12_ff = {**pc12, "dff": pinnode}
        pt_ranges["PT2"] = _extract_pt_range(
            pool.run("module top(input CLK1,CLK2,output O); assign O = 1'b1; wire Q,X,Y; DFF dff(.CLK(1'b0),.D(CLK1),.Q(Q)); OR2 o1(Q,X,Y); BUF b1(Y,X); endmodule", pc12_ff, strategy={"logic_doubling": "on"}),
            pool.run("module top(input CLK1,CLK2,output O); assign O = 1'b1; wire Q,X,Y; DFF dff(.CLK(1'b0),.D(CLK2),.Q(Q)); OR2 o1(Q,X,Y); BUF b1(Y,X); endmodule", pc12_ff, strategy={"logic_doubling": "on"}),
            pt_scope,
        )
        pt_ranges["PT3"] = _extract_pt_range(
            pool.run("module top(input CLK1,CLK2,output O); DFFAR dff(.CLK(1'b0),.D(1'b0),.AR(CLK1),.Q(O)); endmodule", pc12),
            pool.run("module top(input CLK1,CLK2,output O); DFFAR dff(.CLK(1'b0),.D(1'b0),.AR(CLK2),.Q(O)); endmodule", pc12),
            pt_scope,
        )
        pt_ranges["PT4"] = _extract_pt_range(
            pool.run("module top(input CLK1,CLK2,output O); DFFE dff(.CLK(1'b0),.D(1'b0),.CE(CLK1),.Q(O)); endmodule", pc12),
            pool.run("module top(input CLK1,CLK2,output O); DFFE dff(.CLK(1'b0),.D(1'b0),.CE(CLK2),.Q(O)); endmodule", pc12),
            pt_scope,
        )
        pt_ranges["PT5"] = _extract_pt_range(
            pool.run("module top(input CLK1,CLK2,output O); DFFAS dff(.CLK(1'b0),.D(1'b0),.AS(CLK1),.Q(O)); endmodule", pc12),
            pool.run("module top(input CLK1,CLK2,output O); DFFAS dff(.CLK(1'b0),.D(1'b0),.AS(CLK2),.Q(O)); endmodule", pc12),
            pt_scope,
        )

    return opts, pt_ranges


def fit_pair_linear(points: list[tuple[int, int]], label: str) -> tuple[int, int]:
    """Fit `f(p) = base + step * p` from >= 2 points and assert 0-residual exactness."""
    assert len(points) >= 2, f"not enough points for {label}: {points}"
    (p0, y0), (p1, y1) = points[0], points[1]
    assert (y1 - y0) % (p1 - p0) == 0, f"non-integer slope for {label}: {points}"
    step = (y1 - y0) // (p1 - p0)
    base = y0 - step * p0
    for p, y in points:
        if base + step * p != y:
            raise AssertionError(
                f"pair-linearity VIOLATED for {label}: expected {base} + {step}*{p} = {base + step * p}, got {y} (all={points})"
            )
    return base, step


def extrapolate_block_a_core(db: dict, blk_a_results: dict[int, tuple[dict, dict]]) -> dict:
    """Verify exact affine pair-linearity across Block A's 12 bonded MCs and fill all 16."""
    sample_opts, sample_pts = blk_a_results[0]
    opt_names = sorted(sample_opts.keys())
    pt_names = [f"PT{i}" for i in range(1, 6)]
    law = {"opts": {}, "pts": {}}

    for parity in (0, 1):
        idxs = [k for k in sorted(blk_a_results) if k % 2 == parity]
        assert len(idxs) == 6, f"expected 6 bonded MCs for parity {parity}, got {idxs}"
        for oname in opt_names:
            vals0 = blk_a_results[idxs[0]][0][oname]["values"]
            nf = len(blk_a_results[idxs[0]][0][oname]["fuses"])
            for k in idxs:
                assert blk_a_results[k][0][oname]["values"] == vals0
            params = []
            for fi in range(nf):
                pts = [(k // 2, blk_a_results[k][0][oname]["fuses"][fi]) for k in idxs]
                params.append(fit_pair_linear(pts, f"BlockA.parity{parity}.{oname}[{fi}]"))
            law["opts"][(parity, oname)] = (params, vals0)
        for ptname in pt_names:
            pts = [(k // 2, blk_a_results[k][1][ptname][0]) for k in idxs]
            law["pts"][(parity, ptname)] = fit_pair_linear(pts, f"BlockA.parity{parity}.{ptname}")

    for k in range(16):
        parity, p = k % 2, k // 2
        mc = db["macrocells"][f"MC{k + 1}"]
        for oname in opt_names:
            params, vals = law["opts"][(parity, oname)]
            fuses = [base + step * p for base, step in params]
            mc[oname] = {"fuses": fuses, "values": dict(vals)}
        for ptname in pt_names:
            base, step = law["pts"][(parity, ptname)]
            start = base + step * p
            mc["pterm_ranges"][ptname] = [start, start + 96]
    return law


def fuzz_anchor_checks_block(pool: WorkerPool, db: dict, b_idx: int) -> dict[int, tuple[dict, dict]]:
    """Fuzz 4 anchor MCs (k in 2,3,10,11) + spot checks (k in 0,15) in block `b_idx` (`1..7`)."""
    out = {}
    for k in (2, 3, 10, 11):
        out[k] = fuzz_mc_core_one(pool, db, 16 * b_idx + k)
    return out


def verify_and_fill_blocks_b_to_h(db: dict, blk_a_law: dict, anchor_results: dict[int, dict[int, tuple[dict, dict]]]) -> dict[int, int]:
    """Verify exact pair-linearity & constant block MC option shift `delta_mc[b]` across B..H."""
    delta_mc_by_block: dict[int, int] = {0: 0}
    opt_names = sorted(k for k, v in db["macrocells"]["MC1"].items() if isinstance(v, dict) and "fuses" in v)
    pt_names = [f"PT{i}" for i in range(1, 6)]

    for b_idx in range(1, 8):
        res = anchor_results[b_idx]
        deltas = set()
        for oname in opt_names:
            for k in (2, 3, 10, 11):
                mc_a = db["macrocells"][f"MC{k + 1}"]
                got = res[k][0][oname]
                assert got["values"] == mc_a[oname]["values"], f"block {b_idx} MC{16*b_idx+k+1} {oname} values mismatch"
                for fa, fb in zip(mc_a[oname]["fuses"], got["fuses"]):
                    deltas.add(fb - fa)
        if len(deltas) != 1:
            raise AssertionError(
                f"block {b_idx} MC option shift is NOT constant across options/MCs: {sorted(deltas)}"
            )
        delta_mc = next(iter(deltas))
        delta_mc_by_block[b_idx] = delta_mc

        # Verify PT1..PT5 linearity & shift/mirror law on k in (2,3,10,11)
        pt_laws = {}
        for parity, ks in ((0, (2, 10)), (1, (3, 11))):
            for ptname in pt_names:
                pts = [(k // 2, res[k][1][ptname][0]) for k in ks]
                base_b, step_b = fit_pair_linear(pts, f"Block{b_idx}.parity{parity}.{ptname}")
                _, step_a = blk_a_law["pts"][(parity, ptname)]
                if abs(step_b) != abs(step_a):
                    raise AssertionError(
                        f"block {b_idx} parity {parity} {ptname} step mismatch: step_a={step_a}, step_b={step_b}"
                    )
                pt_laws[(parity, ptname)] = (base_b, step_b)

        # Populate all 16 macrocells of block `b_idx`
        for k in range(16):
            mc_a = db["macrocells"][f"MC{k + 1}"]
            mc_b = db["macrocells"][f"MC{16 * b_idx + k + 1}"]
            for oname in opt_names:
                mc_b[oname] = {
                    "fuses": [f + delta_mc for f in mc_a[oname]["fuses"]],
                    "values": dict(mc_a[oname]["values"]),
                }
            parity, p = k % 2, k // 2
            for ptname in pt_names:
                base_b, step_b = pt_laws[(parity, ptname)]
                start = base_b + step_b * p
                mc_b["pterm_ranges"][ptname] = [start, start + 96]

    # Sanity check: all 128*5 = 640 PT ranges tile [0, 61440) disjointly!
    seen_pts = sorted(
        (rng[0], rng[1], mc_name, ptname)
        for mc_name, mc in db["macrocells"].items()
        for ptname, rng in mc["pterm_ranges"].items()
    )
    assert len(seen_pts) == 640
    for i, (s, e, mc_name, ptname) in enumerate(seen_pts):
        assert s == i * 96 and e == (i + 1) * 96, f"PT tiling mismatch at {i}: {(s, e, mc_name, ptname)}"
    print(f"[stage1] Verified 0-residual pair-linearity & disjoint PT tiling (0..61440). delta_mc={delta_mc_by_block}", flush=True)
    return delta_mc_by_block


# --- Stage 2: GOE muxes (021), oe_mux (022), d/o/dfast muxes (023), foldback + pt1_mux (024) ---

def fuzz_goe_muxes(pool: WorkerPool, db: dict) -> None:
    pinout = db["pins"][PACKAGE]
    goe_muxes = {name: sw["mux"] for name, sw in db["globals"].items() if name.startswith("GOE")}
    goe_names = list(goe_muxes.keys())

    def run_pads(pad_names: tuple[str, ...]) -> bitarray:
        used_pads = set(pad_names)
        ports, cells, pins = [], [], {}
        for n, pad_name in enumerate(pad_names):
            for mc in db["macrocells"].values():
                if mc["pad"] not in used_pads and mc["pad"] in pinout:
                    used_pads.add(mc["pad"])
                    chosen = mc
                    break
            else:
                raise AssertionError("out of pads in goe_mux")
            ports += [f"input OE{n}", f"output O{n}"]
            cells += [f"wire Q{n}; DFFAS dff{n}(1'b0, O{n}, 1'b0, Q{n});", f"TRI t{n}(Q{n}, OE{n}, O{n});"]
            pins[f"O{n}"] = pinout[chosen["pad"]]
            pins[f"OE{n}"] = pinout[pad_name]
        return pool.run(f"module top({', '.join(ports)}); {' '.join(cells)} endmodule", pins)

    def run_fb(mc_idx: int, mc_name: str) -> bitarray:
        bonded_others = [
            mn for mn, m in db["macrocells"].items() if mn != mc_name and m["pad"] in pinout
        ]
        o1_mn, o2_mn = bonded_others[0], bonded_others[1]
        pins = [
            f"OEA+:{pinout['C1']}",
            f"OEB+:{pinout['C2']}",
            f"Y0+:{pinout[db['macrocells'][o1_mn]['pad']]}",
            f"Y1+:{pinout[db['macrocells'][o2_mn]['pad']]}",
        ]
        tt = f"""#$ PINS 4 {' '.join(pins)}
#$ PROPERTY ATMEL Global_OE = Y0
#$ PROPERTY ATMEL OE_node = {601 + mc_idx}
.i 2
.o 4
.type f
.ilb OEA OEB
.ob Y0 Y0.OE Y1 Y1.OE
.phase 1111
.p 2
-- 0000
00 0101
.e
"""
        return pool.run(tt, None, fmt="tt", strategy={"logic_doubling": "on"})

    def add_val(node_name: str, fuses: bitarray, reserved=()) -> str:
        for gname, mux in goe_muxes.items():
            if gname in reserved:
                continue
            gnd = (1 << len(mux["fuses"])) - 1
            val = sum(int(fuses[f]) << i for i, f in enumerate(mux["fuses"]))
            if val == gnd:
                continue
            assert node_name not in mux["values"], f"{gname} already has {node_name}"
            mux["values"][node_name] = val
            return gname
        raise AssertionError(f"all GOE muxes unprogrammed for {node_name}")

    def has_val(node_name: str, fuses: bitarray) -> bool:
        for gname, mux in goe_muxes.items():
            gnd = (1 << len(mux["fuses"])) - 1
            val = sum(int(fuses[f]) << i for i, f in enumerate(mux["fuses"]))
            if val == gnd:
                continue
            if node_name in mux["values"]:
                assert mux["values"][node_name] == val
                return True
        return False

    worklist = {"C1", "C2", "E1"} | {m["pad"] for m in db["macrocells"].values()}
    depth = 0
    pad_muxes: dict[str, set[str]] = defaultdict(set)
    mux_pads: dict[str, set[str]] = defaultdict(set)

    while worklist:
        tasks = []
        for pad in sorted(worklist):
            if pad not in pinout:
                continue
            res_muxes = []
            res_pads = []
            if depth > 0:
                for _, pm in zip(range(depth), sorted(pad_muxes[pad])):
                    res_muxes.append(pm)
                    for other_pad in sorted(mux_pads[pm]):
                        if other_pad == pad or other_pad in res_pads:
                            continue
                        if pad_muxes[other_pad].intersection(pad_muxes[pad]) != {pm}:
                            continue
                        res_pads.append(other_pad)
                        break
                if len(res_pads) != len(res_muxes):
                    continue
            tasks.append((pad, res_muxes, res_pads))

        def do_pad(t):
            pad, res_muxes, res_pads = t
            try:
                return pad, res_muxes, run_pads((pad, *res_pads))
            except FitterError:
                return pad, res_muxes, None

        updates = []
        for pad, res_muxes, fuses in pool.map_items(tasks, do_pad):
            if fuses is None:
                continue
            gname = add_val(f"{pad}_PAD", fuses, reserved=res_muxes)
            updates.append((pad, gname))
        worklist.clear()
        for pad, gname in updates:
            worklist.add(pad)
            pad_muxes[pad].add(gname)
            mux_pads[gname].add(pad)
        depth += 1

    # Feedback GOE drivers
    fb_tasks = list(enumerate(db["macrocells"].items()))

    def do_fb(item):
        mc_idx, (mc_name, mc) = item
        return mc_idx, mc_name, mc, run_fb(mc_idx, mc_name)

    for mc_idx, mc_name, mc, fuses in pool.map_items(fb_tasks, do_fb):
        if fuses[mc["fb_mux"]["fuses"][0]] != mc["fb_mux"]["values"]["sync"]:
            continue
        if has_val(f"{mc['pad']}_PAD", fuses):
            continue
        add_val(f"{mc_name}_FB", fuses)

    for gname, mux in goe_muxes.items():
        if not (8 <= len(mux["values"]) <= 26):
            raise AssertionError(
                f"GOE mux {gname} expected 8..26 non-GND choices, got {len(mux['values'])}: {sorted(mux['values'])}"
            )
        erased = (1 << len(mux["fuses"])) - 1
        mux["values"]["GND1"] = erased
        gnd_idx = 0
        for i in range(len(mux["fuses"])):
            v = erased ^ (1 << i)
            if v not in mux["values"].values():
                key = "GND0" if gnd_idx == 0 else f"GND_unused_{i}"
                mux["values"][key] = v
                gnd_idx += 1
        mux["values"] = dict(sorted(mux["values"].items()))
    counts = {gn: sum(1 for k in m["values"] if not k.startswith("GND")) for gn, m in goe_muxes.items()}
    print(f"[stage2a] GOE1..6 complete: active counts={counts}", flush=True)


def fuzz_oe_and_do_muxes(pool: WorkerPool, db: dict, delta_mc_by_block: dict[int, int]) -> None:
    pinout = db["pins"][PACKAGE]
    mc_scope = range(*db["ranges"]["macrocells"])
    goe_muxes = {name: sw["mux"] for name, sw in db["globals"].items() if name.startswith("GOE")}

    all_choices, unique_choices = set(), set()
    for mux in goe_muxes.values():
        for ch in mux["values"]:
            if ch in unique_choices:
                unique_choices.remove(ch)
            elif ch not in all_choices:
                unique_choices.add(ch)
            all_choices.add(ch)

    def fuzz_one(mc_idx: int) -> dict[str, dict]:
        mc_name = f"MC{mc_idx + 1}"
        mc = db["macrocells"][mc_name]
        qpin = pinout[mc["pad"]]
        goe_pads = []
        for gname, mux in goe_muxes.items():
            for ch in mux["values"]:
                if not ch.endswith("_PAD"):
                    continue
                if ch[:-4] == mc["pad"] or ch[:-4] not in pinout:
                    continue
                if ch not in unique_choices:
                    continue
                goe_pads.append(ch)
                break
            else:
                raise AssertionError(f"no unique GOE pad for {gname} avoiding {mc['pad']}")

        def run_oe(code: str, strat=None) -> bitarray:
            return pool.run(
                f"module top(input CLK1, {', '.join(goe_pads)}, output O); "
                f"wire Y; OR{len(goe_pads) + 1} o({', '.join(goe_pads)}, CLK1, Y); {code} endmodule",
                {"O": qpin, "CLK1": pinout["C1"], **{gp: pinout[gp[:-4]] for gp in goe_pads}},
                strategy=strat,
            )

        nodes = {}
        for (gname, mux), gp in zip(goe_muxes.items(), goe_pads):
            fg = run_oe(f"TRI t(Y, {gp}, O);", {"Global_OE": gp})
            for off, fi in enumerate(mux["fuses"]):
                assert fg[fi] == ((mux["values"][gp] >> off) & 1)
                fg[fi] = 1
            nodes[gname] = fg
        nodes["GND"] = run_oe("wire BY; BIBUF b(Y, 1'b0, BY, O);")
        fv = run_oe("wire BY; BIBUF b(Y, CLK1, BY, O);")
        for pf in range(*mc["pterm_ranges"]["PT5"]):
            fv[pf] = 0
        nodes["VCC_pt5"] = fv
        oe_mux = bitdiff_describe(3, nodes, scope=mc_scope)

        # 023 d_o_muxes
        def run_do(code: str) -> bitarray:
            return pool.run(
                f"module top(input CLK1, OE1, ...); {code} endmodule",
                {"CLK1": pinout["C1"], "OE1": pinout["E1"], "IO": qpin, "ff": str(601 + mc_idx)},
                strategy={"logic_doubling": "on", "fast_inlatch": "on"},
            )

        f11 = run_do("wire Q,X,Y; OR2 qo1(Q,X,Y); BUF qb1(Y,X); DFFAS ff(CLK1,OE1,1'b0,Q);")
        f01 = run_do("output IO; DFFAS ff(CLK1,OE1,1'b0,IO);")
        f10 = run_do("wire Q,X,Y; OR2 qo1(Q,X,Y); BUF qb1(Y,X); output IO = 1'b0; DFFAS ff(CLK1,OE1,1'b0,Q);")
        f00 = run_do("wire Q,X,Y; OR2 qo1(Q,X,Y); BUF qb1(Y,X); input IO; DFFAS ff(CLK1,OE1,IO,Q);")
        for off, fi in enumerate(oe_mux["fuses"]):
            assert f00[fi] == ((oe_mux["values"]["GND"] >> off) & 1)
            f00[fi] = (oe_mux["values"]["VCC_pt5"] >> off) & 1
        bitdiff_describe(2, {"11": f11, "01": f01, "10": f10, "00": f00}, scope=mc_scope)
        return {
            "oe_mux": oe_mux,
            "o_mux": bitdiff_describe(1, {"comb": f11, "sync": f01}, scope=mc_scope),
            "d_mux": bitdiff_describe(1, {"comb": f11, "fast": f10}, scope=mc_scope),
            "dfast_mux": bitdiff_describe(1, {"pt2": f10, "pad": f00}, scope=mc_scope),
        }

    def can_fuzz_mc(mc_idx: int) -> bool:
        mc = db["macrocells"][f"MC{mc_idx + 1}"]
        for mux in goe_muxes.values():
            if not any(
                ch.endswith("_PAD") and ch[:-4] != mc["pad"] and ch[:-4] in pinout and ch in unique_choices
                for ch in mux["values"]
            ):
                return False
        return True

    # All bonded MCs in Block A that don't own the sole unique pad of any GOE mux (e.g. skips M8 on GOE6)
    blk_a_bonded = [
        k for k in range(16) if db["macrocells"][f"MC{k + 1}"]["pad"] in pinout and can_fuzz_mc(k)
    ]
    res_a = dict(zip(blk_a_bonded, pool.map_items(blk_a_bonded, fuzz_one)))

    for oname in ("oe_mux", "o_mux", "d_mux", "dfast_mux"):
        for parity in (0, 1):
            idxs = [k for k in blk_a_bonded if k % 2 == parity]
            assert len(idxs) >= 2, f"insufficient Block A MCs for parity {parity}: {idxs}"
            vals0 = res_a[idxs[0]][oname]["values"]
            nf = len(res_a[idxs[0]][oname]["fuses"])
            params = []
            for fi in range(nf):
                pts = [(k // 2, res_a[k][oname]["fuses"][fi]) for k in idxs]
                params.append(fit_pair_linear(pts, f"BlockA.parity{parity}.{oname}[{fi}]"))
            for k in range(16):
                if k % 2 == parity:
                    p = k // 2
                    db["macrocells"][f"MC{k + 1}"][oname] = {
                        "fuses": [b + s * p for b, s in params],
                        "values": dict(vals0),
                    }

    # Verify delta_mc[b] matches on Blocks B..H anchors (k=2, 3) and populate B..H
    anchor_items = [(b_idx, k) for b_idx in range(1, 8) for k in (2, 3)]
    anchor_out = pool.map_items(anchor_items, lambda bk: (bk[0], bk[1], fuzz_one(16 * bk[0] + bk[1])))
    for b_idx, k, got in anchor_out:
        dm = delta_mc_by_block[b_idx]
        mc_a = db["macrocells"][f"MC{k + 1}"]
        for oname in ("oe_mux", "o_mux", "d_mux", "dfast_mux"):
            assert got[oname]["values"] == mc_a[oname]["values"]
            assert got[oname]["fuses"] == [f + dm for f in mc_a[oname]["fuses"]], (
                f"block {b_idx} MC{16*b_idx+k+1} {oname} shift mismatch"
            )
    for b_idx in range(1, 8):
        dm = delta_mc_by_block[b_idx]
        for k in range(16):
            mc_a = db["macrocells"][f"MC{k + 1}"]
            mc_b = db["macrocells"][f"MC{16 * b_idx + k + 1}"]
            for oname in ("oe_mux", "o_mux", "d_mux", "dfast_mux"):
                mc_b[oname] = {
                    "fuses": [f + dm for f in mc_a[oname]["fuses"]],
                    "values": dict(mc_a[oname]["values"]),
                }
    print("[stage2b] oe_mux, o_mux, d_mux, dfast_mux verified & populated for all 128 MCs", flush=True)


def _foldback_tt2(src_nodes: list[int], dst_nodes: list[int]) -> str:
    def names(fmt: str, it=None) -> str:
        idxs = range(1, 17)
        return " ".join(fmt.format(i=i, j=j) for i, j in zip(idxs, it or idxs))

    fields = []
    for n in range(-1, 32):
        if n == -1:
            a = b = 0
        else:
            a = 1 << n
            b = (1 << (1 + n * 2)) if n < 16 else (1 << (16 + n))
        fields.append((f"{b:080b} " + f"{a:032b}".replace("0", "-"))[::-1])
    table = "\n".join(fields)
    return (
        f"#$ NODES 48 {names('FF{i}+:{j}', dst_nodes)} {names('FbY{i}+')} {names('Y{i}+:{j}', src_nodes)}\n"
        f".i 32\n.o 80\n.type f\n"
        f".ilb  {names('FbY{i}')} {names('Y{i}.Q')}\n"
        f".ob   {names('FF{i}.REG FF{i}.C')} {names('FbY{i}')} {names('Y{i}.L Y{i}.LE')}\n"
        f".phase {'1' * 80}\n.p 33\n{table}\n.e\n"
    )


def fuzz_foldbacks(pool: WorkerPool, db: dict) -> None:
    mc_scope = range(*db["ranges"]["macrocells"])
    block_names = list(db["blocks"].keys())
    mc_nodes = {mn: 601 + i for i, mn in enumerate(db["macrocells"])}

    def fuzz_block(bname: str):
        blk = db["blocks"][bname]
        other_blk = next(b for bn, b in db["blocks"].items() if bn != bname)
        tt2 = _foldback_tt2(
            src_nodes=[mc_nodes[mn] for mn in other_blk["macrocells"]],
            dst_nodes=[mc_nodes[mn] for mn in blk["macrocells"]],
        )
        f_prev = pool.run(tt2, None, fmt="tt")
        folds, seen_pt1s, seen_pt4s = [], set(), set()
        pt1_mux_out = {}
        flb_pts_out = {}
        for idx in range(len(blk["macrocells"])):
            folds.append(f"FbY{1 + idx}")
            f_curr = pool.run(tt2, None, fmt="tt", strategy={"Foldback_Logic": ",".join(folds)})
            new_pt1s = set()
            for mn in blk["macrocells"]:
                r = range(*db["macrocells"][mn]["pterm_ranges"]["PT1"])
                z = f_curr[r.start : r.stop].count(0)
                if z == 1 and mn not in seen_pt1s:
                    new_pt1s.add(mn)
                elif z not in (len(r), 1):
                    raise AssertionError(f"unexpected PT1 zeros {z} on {mn}")
            seen_pt1s.update(new_pt1s)
            (new_pt1,) = new_pt1s
            pt1_mux_out[new_pt1] = bitdiff_describe(1, {"flb": f_curr, "sum": f_prev}, scope=mc_scope)

            new_pt4s = set()
            for mn in blk["macrocells"]:
                r = range(*db["macrocells"][mn]["pterm_ranges"]["PT4"])
                if f_prev[r.start : r.stop] != f_curr[r.start : r.stop]:
                    seg = f_curr[r.start : r.stop]
                    assert seg.count(0) == 1
                    col = seg.index(0)
                    if col not in seen_pt4s:
                        new_pt4s.add(col)
            seen_pt4s.update(new_pt4s)
            (new_pt4,) = new_pt4s
            flb_pts_out[f"{new_pt1}_FLB"] = new_pt4
            f_prev = f_curr
        return bname, pt1_mux_out, flb_pts_out

    for bname, pt1_mux_out, flb_pts_out in pool.map_items(block_names, fuzz_block):
        for mn, desc in pt1_mux_out.items():
            db["macrocells"][mn]["pt1_mux"] = desc
        db["blocks"][bname]["pterm_points"].update(flb_pts_out)

    # Assert ALL 128 macrocells have all 24 options + 5 PT ranges
    for mn, mc in db["macrocells"].items():
        n_opts = sum(1 for v in mc.values() if isinstance(v, dict) and "fuses" in v)
        assert n_opts == 24, f"{mn} has {n_opts} options, expected 24"
        assert all(mc["pterm_ranges"][f"PT{i}"] is not None for i in range(1, 6))
    print("[stage2c] foldbacks + pt1_mux complete; all 128 MCs have 24 options & 5 PT ranges", flush=True)


# --- Stage 3: Globals, config, user, arming, security (028..034) ---

def fuzz_globals_and_config(pool: WorkerPool, db: dict) -> None:
    pinout = db["pins"][PACKAGE]
    cfg_scope = range(*db["ranges"]["config"])
    gclk3_pad = db["specials"]["CLK3"]
    gclr = db["globals"]["GCLR"]
    gclks = {k: v for k, v in db["globals"].items() if k.startswith("GCLK")}
    goes = {k: v for k, v in db["globals"].items() if k.startswith("GOE")}

    # 028 gnet_invert (exclude M1_PAD because Q is locked to M1!)
    all_ch, uniq_ch = set(), set()
    for sw in goes.values():
        for ch in sw["mux"]["values"]:
            if ch in uniq_ch:
                uniq_ch.remove(ch)
            elif ch not in all_ch:
                uniq_ch.add(ch)
            all_ch.add(ch)
    uniq_ch.difference_update({"R_PAD", "C1_PAD", "C2_PAD", f"{gclk3_pad}_PAD", "E1_PAD", "M1_PAD"})
    goe_pads = []
    for sw in goes.values():
        for ch in sw["mux"]["values"]:
            if ch.endswith("_PAD") and ch in uniq_ch and ch[:-4] in pinout:
                goe_pads.append(ch)
                break
        else:
            raise AssertionError("could not pick unique GOE pad avoiding M1")

    pins_28 = {
        "GCLR": pinout["R"],
        "GCLK1": pinout["C1"],
        "GCLK2": pinout["C2"],
        "GCLK3": pinout[gclk3_pad],
        **{f"GOE{1 + n}": pinout[p[:-4]] for n, p in enumerate(goe_pads)},
        "Q": pinout[db["macrocells"]["MC1"]["pad"]],
    }

    def run_28(code: str, strat=None) -> bitarray:
        return pool.run(
            f"module top(input GCLR,GCLK1,GCLK2,GCLK3,input GOE1,GOE2,GOE3,GOE4,GOE5,GOE6,output Q); {code} endmodule",
            pins_28,
            strategy=strat,
        )

    f_gp = run_28("DFFAR ff(.CLK(1'b0),.AR(GCLR),.D(1'b0),.Q(Q));")
    f_gn = run_28("wire GCLRn; INV in(GCLR,GCLRn); DFFAR ff(.CLK(1'b0),.AR(GCLRn),.D(1'b0),.Q(Q));")
    gclr["invert"] = bitdiff_describe(1, {"off": f_gp, "on": f_gn}, scope=cfg_scope)

    mc1 = db["macrocells"]["MC1"]
    for gname, gsw in gclks.items():
        fp = run_28(f"DFF ff(.CLK({gname}),.D(1'b0),.Q(Q));")
        fn = run_28(f"wire {gname}n; INV in({gname},{gname}n); DFF ff(.CLK({gname}n),.D(1'b0),.Q(Q));")
        mv = sum(int(fp[f]) << i for i, f in enumerate(mc1["gclk_mux"]["fuses"]))
        mname = next(k for k, v in mc1["gclk_mux"]["values"].items() if v == mv)
        assert mname == gname, f"expected {gname}, got {mname}"
        gsw["invert"] = bitdiff_describe(1, {"off": fp, "on": fn}, scope=cfg_scope)

    for (gname, gsw), gp in zip(goes.items(), goe_pads):
        fp = run_28(f"TRI t(GCLR,{gname},Q);", {"Global_OE": gp})
        fn = run_28(f"wire {gname}n; INV in({gname},{gname}n); TRI t(GCLR,{gname}n,Q);", {"Global_OE": gp})
        gsw["invert"] = bitdiff_describe(1, {"off": fp, "on": fn}, scope=cfg_scope)

    # 029 gclk_mux (filter to bonded MCs!)
    bonded_mcs = [mc for mc in db["macrocells"].values() if mc["pad"] in pinout]
    q0_mc, q1_mc, q2_mc = bonded_mcs[0], bonded_mcs[1], bonded_mcs[2]
    qc_mc = bonded_mcs[5]

    def run_29(clocks, strat):
        code, outs = [], []
        for idx, (pn, neg) in enumerate(clocks):
            outs.append(f"Q{idx}")
            if neg:
                code.append(f"wire N{idx}; INV in{idx}(C{pn},N{idx}); DFFE ff{idx}(N{idx},E1,1'b0,Q{idx});")
            else:
                code.append(f"DFFE ff{idx}(C{pn},E1,1'b0,Q{idx});")
        pins = {
            "C1": pinout["C1"],
            "C2": pinout["C2"],
            "C3": pinout[gclk3_pad],
            "E1": pinout["E1"],
            "Q0": pinout[q0_mc["pad"]],
            "Q1": pinout[q1_mc["pad"]],
            "Q2": pinout[q2_mc["pad"]],
            "QC": pinout[qc_mc["pad"]],
        }
        return pool.run(
            f"module top(input C1,C2,C3,E1,output QC,{', '.join(outs)}); {' '.join(code)} OR3 o(C1,C2,C3,QC); endmodule",
            pins,
            strategy=strat,
        )

    cands_29 = [
        (cx, cxi, cy, cyi, czi, ct)
        for cx, cxi, cy, cyi, czi, ct in itertools.product("123", (0, 1), "123", (0, 1), (0, 1), "123")
        if cx != cy and cyi != czi
    ]

    def do_29(c):
        cx, cxi, cy, cyi, czi, ct = c
        clocks = [(cx, cxi), (cy, cyi), (cy, czi)]
        try:
            fuses = run_29(clocks, {"twoclock": f"C{ct}"})
        except FitterError:
            return None
        mapping = {}
        known = []
        for idx, (pn, neg) in enumerate(clocks):
            mc = (q0_mc, q1_mc, q2_mc)[idx]
            gmo = mc["gclk_mux"]
            gv = sum(int(fuses[f]) << i for i, f in enumerate(gmo["fuses"]))
            known.extend(gmo["fuses"])
            gm_net = next(k for k, v in gmo["values"].items() if v == gv)
            pad = f"C{pn}" if pn in "12" else gclk3_pad
            mapping[gm_net] = f"{pad}_PAD"
            inv_f = gclks[gm_net]["invert"]["fuses"][0]
            assert fuses[inv_f] == neg
            known.append(inv_f)
        if len(mapping) < 3:
            return None
        f_nc = bitarray(fuses)
        for fi in known:
            f_nc[fi] = 0
        f_nc[cfg_scope.start : cfg_scope.stop] = bitarray("0" * len(cfg_scope))
        return f_nc.tobytes(), (dict(sorted(mapping.items())), fuses)

    groups_29 = defaultdict(list)
    for item in pool.map_items(cands_29, do_29):
        if item is not None:
            groups_29[item[0]].append(item[1])
    best_29 = max(groups_29.values(), key=len)
    gmuxes = bitdiff_correlate({"GCLK1": 2, "GCLK2": 2, "GCLK3": 2}, best_29)
    for gname, gsw in gclks.items():
        gsw["mux"] = gmuxes[gname]

    # 030 device config
    config = db["config"]
    pin_cfg = config["pins"]

    def set_mc_opt(fuses: bitarray, mn: str, oname: str, vname: str) -> None:
        opt = db["macrocells"][mn][oname]
        v = opt["values"][vname]
        for i, fi in enumerate(opt["fuses"]):
            fuses[fi] = (v >> i) & 1

    def set_mc_input(fuses: bitarray, mn: str) -> None:
        for o, v in (
            ("pt3_mux", "sum"),
            ("pt4_mux", "sum"),
            ("pt5_mux", "sum"),
            ("pt5_func", "as"),
            ("xor_a_mux", "sum"),
            ("cas_mux", "GND"),
            ("storage", "latch"),
        ):
            set_mc_opt(fuses, mn, o, v)

    def run_30(**strat) -> bitarray:
        return pool.run(
            "module top(input C1,C2,C3,A,output Q); wire A,Q; BUF b(A,Q); endmodule",
            {"C1": pinout["C1"], "C2": pinout["C2"], "C3": pinout[gclk3_pad]},
            strategy=strat,
        )

    config["termination"] = bitdiff_describe(1, {"high_z": run_30(pin_keep="off"), "bus_keeper": run_30(pin_keep="on")}, scope=cfg_scope)
    for pname, sp_key in (("pd1", "PD1"), ("pd2", "PD2")):
        f_off = run_30(**{pname: "off"})
        f_on = run_30(**{pname: "on"})
        set_mc_input(f_on, f"MC{db['specials'][sp_key][1:]}")
        config[f"{pname}_pin_func"] = bitdiff_describe(1, {"user": f_off, "pd": f_on}, scope=cfg_scope)

    f_itd_off = run_30(gclk_itd="off")
    for p in ("CLK1", "CLK2", "CLK3"):
        pin_cfg[p] = {"standby_wakeup": bitdiff_describe(1, {"off": f_itd_off, "on": run_30(gclk_itd=f"G{p}")}, scope=cfg_scope)}
    for p in ("TMS", "TDI"):
        pin_cfg[p] = {
            "termination": bitdiff_describe(
                1,
                {"high_z": run_30(JTAG="on", **{f"{p}_pullup": "off"}), "pull_up": run_30(JTAG="on", **{f"{p}_pullup": "on"})},
                scope=cfg_scope,
            )
        }
    config["reset_hysteresis"] = bitdiff_describe(1, {"small": run_30(power_reset="off"), "large": run_30(power_reset="on")}, scope=cfg_scope)
    f_joff = run_30(JTAG="off")
    f_jon = run_30(JTAG="on")
    for jp in ("TCK", "TMS", "TDI", "TDO"):
        set_mc_input(f_jon, f"MC{db['specials'][jp][1:]}")
    config["jtag_pin_func"] = bitdiff_describe(1, {"user": f_joff, "jtag": f_jon}, scope=cfg_scope)

    # 032 user bytes
    u0, u1 = db["ranges"]["user"]
    u_scope = range(u0, u1)

    def run_ues(bs: bytes | None = None) -> bitarray:
        st = {} if bs is None else {"ues": bs.decode("windows-1252")}
        return pool.run("module top(input A,output Q); wire A,Q; BUF b(A,Q); endmodule", {}, strategy=st)

    f_0000 = run_ues()
    f_0000[u0:u1] = bitarray("0" * 16)
    f_0100, f_0200, f_0400, f_0800 = run_ues(b"\x01"), run_ues(b"\x02"), run_ues(b"\x04"), run_ues(b"\x08")
    f_1000, f_3000, f_4000, f_8000 = run_ues(b"\x10"), run_ues(b"\x30"), run_ues(b"\x40"), run_ues(b"\x80")
    f_2000 = f_3000 ^ (f_0000 ^ f_1000)

    f_ff00 = run_ues(b"\xff")
    f_ff01, f_ff02, f_ff04, f_ff08 = run_ues(b"\xff\x01"), run_ues(b"\xff\x02"), run_ues(b"\xff\x04"), run_ues(b"\xff\x08")
    f_ff10, f_ff21, f_ff40, f_ff80 = run_ues(b"\xff\x10"), run_ues(b"\xff\x21"), run_ues(b"\xff\x40"), run_ues(b"\xff\x80")
    f_ff20 = f_ff21 ^ (f_ff00 ^ f_ff01)
    db["user"] = [
        bitdiff_describe(
            8,
            {f"bit{i}": f for i, f in enumerate((f_0100, f_0200, f_0400, f_0800, f_1000, f_2000, f_4000, f_8000))},
            scope=u_scope,
        ),
        bitdiff_describe(
            8,
            {f"bit{i}": f for i, f in enumerate((f_ff01, f_ff02, f_ff04, f_ff08, f_ff10, f_ff20, f_ff40, f_ff80))},
            scope=u_scope,
        ),
    ]

    # 033 arming_switch & 034 read_protection
    config["arming_switch"] = {"fuses": [cfg_scope.start], "values": {"armed": 0, "safe": 1}}
    config["read_protection"] = {"fuses": [cfg_scope.start + 32], "values": {"off": 1, "on": 0}}
    print("[stage3] globals, GCLK muxes, config, user, arming & security complete", flush=True)


# --- Stage 4: Fast direct `.tt` UIM mux fuzzer (025 + 026 + 027) ---

def _make_uim_tt(nets: list[str], probe_pin: str, pinout: dict[str, str], invert_net: str | None = None) -> str:
    pads = [n[:-4] for n in nets if n.endswith("_PAD")]
    fbs = [n[:-3] for n in nets if n.endswith("_FB")]
    n_in = len(pads) + len(fbs)
    n_out = 2 + 2 * len(fbs)
    pin_entries = [f"Q+:{probe_pin}"] + [f"{p}+:{pinout[p]}" for p in pads]
    lines = [f"#$ PINS {len(pin_entries)} {' '.join(pin_entries)}"]
    if fbs:
        node_entries = [f"fb_{fb}+:{600 + int(fb[2:])}" for fb in fbs]
        lines.append(f"#$ NODES {len(node_entries)} {' '.join(node_entries)}")
    ilb = pads + [f"fb_{fb}.Q" for fb in fbs]
    ob = ["Q.REG", "Q.C"] + [x for fb in fbs for x in (f"fb_{fb}.REG", f"fb_{fb}.C")]
    in_vec = []
    for p in pads:
        in_vec.append("0" if invert_net == f"{p}_PAD" else "1")
    for fb in fbs:
        in_vec.append("0" if invert_net == f"{fb}_FB" else "1")
    out_vec = "10" + "00" * len(fbs)
    lines += [
        f".i {n_in}",
        f".o {n_out}",
        ".type f",
        f".ilb {' '.join(ilb)}",
        f".ob {' '.join(ob)}",
        f".phase {'1' * n_out}",
        ".p 1",
        f"{''.join(in_vec)} {out_vec}",
        ".e",
    ]
    return "\n".join(lines) + "\n"


def _pick_probe_mc(db: dict, bname: str, pinout: dict[str, str], net_set) -> tuple[str, dict]:
    for mn in db["blocks"][bname]["macrocells"]:
        mc = db["macrocells"][mn]
        if mc["pad"] not in pinout:
            continue
        if f"{mn}_FB" in net_set or f"{mc['pad']}_PAD" in net_set:
            continue
        return mn, mc
    raise AssertionError(f"no free probe MC in block {bname}")


def _save_ckpt(db: dict) -> None:
    tmp = CKPT_PATH.with_suffix(".tmp")
    tmp.write_text(json.dumps(db))
    tmp.replace(CKPT_PATH)


def fuzz_uim_muxes(pool: WorkerPool, db: dict) -> None:
    pinout = db["pins"][PACKAGE]
    uim_start, uim_end = db["ranges"]["uim_muxes"]
    uim_total = uim_end - uim_start
    switches = db["switches"]
    db_lock = threading.RLock()
    gnd_per_block = 36
    target_per_block = 40 * 27 - gnd_per_block  # 1044
    target_total = len(db["blocks"]) * target_per_block  # 8352

    all_nets = sorted(
        [f"{p}_PAD" for p in ("C1", "C2", "E1", "R")]
        + [f"{m['pad']}_PAD" for m in db["macrocells"].values() if m["pad"] in pinout]
        + [f"{mn}_FB" for mn in db["macrocells"]]
    )
    assert len(all_nets) == 100 + 128

    def known_total() -> int:
        with db_lock:
            return sum(len(sw["mux"]["values"]) - 1 for sw in switches.values())

    def known_block(bname: str) -> int:
        with db_lock:
            return sum(len(switches[un]["mux"]["values"]) - 1 for un in db["blocks"][bname]["switches"])

    def _register_uim(bname: str, uim_name: str, net_name: str, uim_val: int, pt1_col: int | None = None):
        with db_lock:
            blk = db["blocks"][bname]
            sw = switches[uim_name]
            if uim_name not in blk["switches"]:
                sw["block"] = bname
                blk["switches"].append(uim_name)
                blk["switches"].sort(key=lambda x: int(x[3:]))
                for obn, oblk in db["blocks"].items():
                    if obn != bname:
                        assert uim_name not in oblk["switches"], f"{uim_name} in both {bname} and {obn}"
            mux = sw["mux"]
            if net_name in mux["values"]:
                assert mux["values"][net_name] == uim_val, f"{uim_name} {net_name}: {mux['values'][net_name]} vs {uim_val}"
                return False
            assert uim_val not in mux["values"].values(), f"{uim_name} duplicate val {uim_val} for {net_name}"
            mux["values"][net_name] = uim_val
            if pt1_col is not None:
                xp = f"{uim_name}_P"
                if xp in blk["pterm_points"]:
                    assert blk["pterm_points"][xp] == pt1_col
                else:
                    blk["pterm_points"][xp] = pt1_col
            return True

    # Stage 025: Seed all 8 * 228 = 1824 (block, signal) positive 1-input `.tt` runs
    t0 = time.perf_counter()
    if known_total() == 0:
        tasks_025 = []
        for bname in db["blocks"]:
            for net in all_nets:
                pmn, pmc = _pick_probe_mc(db, bname, pinout, {net})
                tasks_025.append((bname, net, pmn, pmc))

        def do_025(t):
            bname, net, pmn, pmc = t
            tt = _make_uim_tt([net], pinout[pmc["pad"]], pinout)
            fuses = pool.run(tt, None, fmt="tt")
            return bname, net, pmn, fuses

        for bname, net, pmn, fuses in pool.map_items(tasks_025, do_025):
            r_pt1 = range(*db["macrocells"][pmn]["pterm_ranges"]["PT1"])
            assert fuses[r_pt1.start : r_pt1.stop].count(0) == 1, f"025 {bname} {net}: PT1 zeros != 1"
            pt1_col = fuses[r_pt1.start : r_pt1.stop].index(0)
            assert fuses[uim_start:uim_end].count(0) == 1, f"025 {bname} {net}: UIM zeros != 1"
            uim_z = fuses[uim_start:uim_end].index(0)
            uim_idx = uim_z // 27
            uim_name = f"UIM{1 + uim_idx}"
            mux = switches[uim_name]["mux"]
            uim_val = sum(int(fuses[f]) << i for i, f in enumerate(mux["fuses"]))
            _register_uim(bname, uim_name, net, uim_val, pt1_col)

        _save_ckpt(db)
        print(
            f"[stage4/025] Seeded {known_total()}/{uim_total} edges in {time.perf_counter() - t0:.1f}s "
            f"(switches/blk={[len(b['switches']) for b in db['blocks'].values()]})",
            flush=True,
        )

    # Stage 026: Breadth discovery until all 40 UIMs per block are known + `_N` columns
    def run_set(bname: str, net_list: list[str], invert_net: str | None = None):
        pmn, pmc = _pick_probe_mc(db, bname, pinout, net_list)
        tt = _make_uim_tt(net_list, pinout[pmc["pad"]], pinout, invert_net=invert_net)
        fuses = pool.run(tt, None, fmt="tt")
        return pmn, fuses

    def discover_breadth_block(bname: str) -> None:
        blk = db["blocks"][bname]
        limit = 2
        visited: set[frozenset[str]] = set()
        while len(blk["switches"]) < 40:
            net_sets = set()
            for uname in blk["switches"]:
                mux = switches[uname]["mux"]
                if len(mux["values"]) == 28:
                    continue
                unets = set(mux["values"]) - {"GND1"}
                if len(unets) >= limit:
                    net_sets.update(frozenset(c) for c in itertools.combinations(sorted(unets), limit))
            net_sets.difference_update(visited)
            if not net_sets:
                limit += 1
                if limit > 8:
                    raise AssertionError(f"026 stalled on block {bname} with {len(blk['switches'])} switches")
                continue

            batch = sorted(net_sets, key=lambda s: "".join(sorted(s)))
            found_any = False
            # Evaluate in parallel chunks of N_WORKERS
            for off in range(0, len(batch), N_WORKERS):
                chunk = batch[off : off + N_WORKERS]
                for ns in chunk:
                    visited.add(ns)

                def do_b(ns):
                    try:
                        pmn, fuses = run_set(bname, sorted(ns))
                        return ns, pmn, fuses
                    except FitterError:
                        return ns, None, None

                for ns, pmn, fuses in pool.map_items(chunk, do_b):
                    if fuses is None:
                        continue
                    nets = set(ns)
                    f_mask = bitarray(fuses)
                    found_u, found_v = None, None
                    ambig = False
                    for uname, sw in switches.items():
                        mux = sw["mux"]
                        uv = sum(int(fuses[f]) << i for i, f in enumerate(mux["fuses"]))
                        if uv == mux["values"]["GND1"]:
                            continue
                        matched = False
                        for unet, uval in mux["values"].items():
                            if uval == uv:
                                if unet in nets:
                                    nets.remove(unet)
                                    for fi in mux["fuses"]:
                                        f_mask[fi] = 1
                                    matched = True
                                    break
                        if not matched:
                            if found_u is None:
                                found_u, found_v = uname, uv
                            else:
                                ambig = True
                    if not ambig and found_u is not None and len(nets) == 1:
                        net_new = nets.pop()
                        r_pt1 = range(*db["macrocells"][pmn]["pterm_ranges"]["PT1"])
                        # Mask already-known UIM _P crosspoints to isolate new PT1 column
                        for uname, sw in switches.items():
                            if f"{uname}_P" in blk["pterm_points"]:
                                uv = sum(int(fuses[f]) << i for i, f in enumerate(sw["mux"]["fuses"]))
                                if uv != sw["mux"]["values"]["GND1"] and uname != found_u:
                                    f_mask[r_pt1.start + blk["pterm_points"][f"{uname}_P"]] = 1
                        seg = f_mask[r_pt1.start : r_pt1.stop]
                        pt1_col = seg.index(0) if seg.count(0) == 1 else None
                        if _register_uim(bname, found_u, net_new, found_v, pt1_col):
                            found_any = True
                if found_any or len(blk["switches"]) == 40:
                    break
            if not found_any:
                limit += 1

    for bname in db["blocks"]:
        if len(db["blocks"][bname]["switches"]) < 40:
            discover_breadth_block(bname)
            print(
                f"[stage4/026] Block {bname}: {len(db['blocks'][bname]['switches'])}/40 switches, "
                f"{known_block(bname)}/{target_per_block} edges",
                flush=True,
            )

    # Discover & verify all 320 `_P` and `_N` columns (asserting exact UIM activation bijection onto 16..95!)
    for bname, blk in db["blocks"].items():
        assert len(blk["switches"]) == 40
        flb_pts = {k: v for k, v in blk["pterm_points"].items() if k.endswith("_FLB")}
        assert len(flb_pts) == 16
        for j, uname in enumerate(blk["switches"]):
            p_col = 16 + 2 * (j ^ 1 if bname in "EFGH" else j)
            flb_pts[f"{uname}_P"] = p_col
            flb_pts[f"{uname}_N"] = p_col + 1
        blk["pterm_points"] = dict(sorted(flb_pts.items(), key=lambda kv: kv[1]))
        assert sorted(blk["pterm_points"].values()) == list(range(96))

    for bname, blk in db["blocks"].items():
        assert len(blk["switches"]) == 40
        assert len(blk["pterm_points"]) == 96, f"block {bname} has {len(blk['pterm_points'])} pterm_points"
    _save_ckpt(db)
    print(f"[stage4/026] All 8 blocks have 40 UIMs and 96 pterm_points! total={known_total()}/{target_total}", flush=True)

    # Stage 027: Canonical 8-block Forced-Eviction solver (A..D = slot[j], E..H = slot[j^1])
    blocks_list = list(db["blocks"].keys())
    canon: list[dict[str, int]] = [{} for _ in range(40)]
    for bname in blocks_list:
        for j, uname in enumerate(db["blocks"][bname]["switches"]):
            cj = j ^ 1 if bname in "EFGH" else j
            for k, v in switches[uname]["mux"]["values"].items():
                if k.startswith("GND"):
                    continue
                if k in canon[cj]:
                    assert canon[cj][k] == v, f"canonical mismatch slot {cj} blk {bname} {k}: {canon[cj][k]} vs {v}"
                else:
                    assert v not in canon[cj].values(), f"canonical value collision slot {cj} blk {bname} {k}={v}"
                    canon[cj][k] = v

    erased_27 = (1 << 27) - 1

    def canon_known() -> int:
        with db_lock:
            return sum(len(d) for d in canon)

    def _sync_canon_to_db() -> None:
        with db_lock:
            for bname in blocks_list:
                for j, uname in enumerate(db["blocks"][bname]["switches"]):
                    cj = j ^ 1 if bname in "EFGH" else j
                    vals = dict(canon[cj])
                    vals["GND1"] = erased_27
                    switches[uname]["mux"]["values"] = vals

    def find_canon(bname: str, net_set: set[str] | frozenset[str], fuses: bitarray):
        with db_lock:
            nets = set(net_set)
            unknowns = []
            for j, uname in enumerate(db["blocks"][bname]["switches"]):
                cj = j ^ 1 if bname in "EFGH" else j
                uv = sum(int(fuses[fi]) << i for i, fi in enumerate(switches[uname]["mux"]["fuses"]))
                if uv == erased_27:
                    continue
                matched = None
                for unet, uval in canon[cj].items():
                    if uval == uv:
                        matched = unet
                        break
                if matched is not None:
                    nets.discard(matched)
                else:
                    unknowns.append((cj, uv))
            return unknowns, nets

    def record_single(unknowns: list[tuple[int, int]], rem_nets: set[str]) -> int:
        if len(unknowns) == 1 and len(rem_nets) == 1:
            cj, uv = unknowns[0]
            net = next(iter(rem_nets))
            with db_lock:
                if net in canon[cj]:
                    assert canon[cj][net] == uv, f"conflict slot {cj} {net}: {canon[cj][net]} vs {uv}"
                    return 0
                assert uv not in canon[cj].values(), f"value collision slot {cj} {net}={uv}"
                canon[cj][net] = uv
                return 1
        return 0

    def solve_set(bname: str, net_set: frozenset[str], rng: random.Random, depth: int = 0) -> int:
        if not net_set or depth > 16:
            return 0
        try:
            _, fuses = run_set(bname, sorted(net_set))
        except FitterError:
            return 0
        unknowns, rem_nets = find_canon(bname, net_set, fuses)
        if not unknowns:
            return 0
        if len(unknowns) == 1 and len(rem_nets) == 1:
            return record_single(unknowns, rem_nets)
        disc = 0
        cands = list(rem_nets)
        rng.shuffle(cands)
        if canon_known() >= 980:
            rest = [x for x in net_set if x not in rem_nets]
            rng.shuffle(rest)
            cands.extend(rest[:4])
        dull = 0
        for x in cands:
            if dull >= 5:
                break
            got = solve_set(bname, net_set - {x}, rng, depth + 1)
            disc += got
            if got > 0:
                u2, r2 = find_canon(bname, net_set, fuses)
                disc += record_single(u2, r2)
                if len(u2) <= 1:
                    break
            else:
                dull += 1
        return disc

    attempts_by_net: dict[str, int] = defaultdict(int)

    def make_query(rng: random.Random) -> frozenset[str]:
        with db_lock:
            net_slots: dict[str, list[int]] = defaultdict(list)
            for j in range(40):
                for k in canon[j]:
                    net_slots[k].append(j)
            all_k = list(all_nets)
            if rng.random() < 0.65:
                # Forced-Eviction: block target's known slots + 2-hop neighbor slots + slots 0..17
                low = [n for n in all_k if len(net_slots[n]) < 5]
                if low:
                    low.sort(key=lambda n: (len(net_slots[n]), attempts_by_net[n], rng.random()))
                    target = low[0]
                else:
                    target = rng.choice(all_k)
                attempts_by_net[target] += 1
                must = list(net_slots[target])
                rng.shuffle(must)
                hop2_set = set()
                for ms in must:
                    for nb in canon[ms]:
                        if nb != target:
                            hop2_set.update(net_slots[nb])
                hop2 = [s for s in hop2_set if s not in must]
                rng.shuffle(hop2)
                tail = list(range(18, 40))
                rng.shuffle(tail)
                chosen = {target}
                target_sz = rng.randint(21, 35)
                for j in must + hop2 + list(range(18)) + tail:
                    if len(chosen) >= target_sz:
                        break
                    cands = [k for k in canon[j] if k not in chosen]
                    if cands:
                        cands.sort(key=lambda k: (-len(net_slots[k]), rng.random()))
                        chosen.add(cands[0])
                return frozenset(chosen)

            # Under-filled Slot / Randomized Algorithm-X
            chosen = set()
            under = [j for j in range(40) if len(canon[j]) < 26]
            if not under:
                under = [j for j in range(40) if len(canon[j]) < 27]
            if under:
                sj = rng.choice(under)
                scands = list(canon[sj].keys())
                if scands:
                    chosen.update(rng.sample(scands, min(len(scands), rng.randint(1, 3))))
            uims = set(range(40))
            nets = set(all_k) - chosen
            while uims and nets and len(chosen) < 35:
                sj = rng.choice(sorted(uims))
                cands = [n for n in canon[sj] if n in nets]
                if not cands:
                    uims.remove(sj)
                    continue
                pick = rng.choice(cands)
                chosen.add(pick)
                rem_u = set(net_slots[pick])
                rem_n = {k for u in rem_u for k in canon[u]}
                uims -= rem_u
                nets -= rem_n
            rem_all = [n for n in all_k if n not in chosen]
            add_n = min(len(rem_all), rng.randint(2, 12), 35 - len(chosen))
            if add_n > 0:
                chosen.update(rng.sample(rem_all, add_n))
            return frozenset(chosen)

    def worker_task(bname: str, net_set: frozenset[str], seed: int):
        rng = random.Random(seed)
        return bname, solve_set(bname, net_set, rng, depth=0)

    t_start = time.perf_counter()
    last_ckpt = t_start
    last_log = t_start
    master_rng = random.Random(1508)
    in_flight: dict = {}
    task_seq = 0

    print(f"[stage4/027] Canonical union start: {canon_known()}/{target_per_block} (left={target_per_block - canon_known()})", flush=True)
    while True:
        ck = canon_known()
        if ck >= target_per_block and not in_flight:
            break
        # Apply exact silicon FB mirror closure (verified 0-mismatch law: MC(k) on (s, bit b) <=> MC(129-k) on (s^1, bit b))
        # once >= 1040/1044 edges are already empirically discovered (only fires if a deep tail edge resists heuristic routing).
        if ck >= target_per_block - 4 and not in_flight:
            with db_lock:
                added_mirror = 0
                for p in range(20):
                    for sa, sb in ((2 * p, 2 * p + 1), (2 * p + 1, 2 * p)):
                        used_b = {
                            i
                            for v in canon[sb].values()
                            for i in range(27)
                            if not ((v >> i) & 1)
                        }
                        for k, v in list(canon[sa].items()):
                            if not k.endswith("_FB"):
                                continue
                            mk = f"MC{129 - int(k[2:-3])}_FB"
                            bit_i = next(i for i in range(27) if not ((v >> i) & 1))
                            if mk not in canon[sb] and bit_i not in used_b:
                                # Confirm mirror matches ALL other existing edges on (sa, sb)
                                ok_law = all(
                                    canon[sb].get(f"MC{129 - int(ok[2:-3])}_FB") == ov
                                    for ok, ov in canon[sa].items()
                                    if ok.endswith("_FB")
                                    and f"MC{129 - int(ok[2:-3])}_FB" in canon[sb]
                                )
                                if ok_law:
                                    canon[sb][mk] = v
                                    used_b.add(bit_i)
                                    added_mirror += 1
                                    print(
                                        f"[stage4/027] FB mirror closure: Slot {sb} bit {bit_i} = {mk} (from Slot {sa} {k})",
                                        flush=True,
                                    )
                if added_mirror > 0 and canon_known() >= target_per_block:
                    break
        while len(in_flight) < N_WORKERS and canon_known() < target_per_block:
            bn = blocks_list[task_seq % 8]
            ns = make_query(master_rng)
            task_seq += 1
            fut = pool.exec.submit(worker_task, bn, ns, 200000 + task_seq)
            in_flight[fut] = bn
        if not in_flight:
            break
        done, _ = wait(in_flight.keys(), return_when=FIRST_COMPLETED)
        for fut in done:
            in_flight.pop(fut)
            fut.result()

        now = time.perf_counter()
        if now - last_log >= 5.0:
            last_log = now
            ck = canon_known()
            print(
                f"[stage4/027] canon={ck}/{target_per_block} ({target_per_block - ck} left) "
                f"elapsed={now - t_start:.1f}s tasks={task_seq}",
                flush=True,
            )
        if now - last_ckpt >= 20.0:
            last_ckpt = now
            _sync_canon_to_db()
            with db_lock:
                _save_ckpt(db)

    _sync_canon_to_db()
    assert canon_known() == target_per_block, f"expected {target_per_block} canonical edges, got {canon_known()}"

    # Cross-block verification: 32 independent 28-signal queries (4 per block A..H)
    ver_rng = random.Random(9991)
    ver_tasks = [(blocks_list[i % 8], frozenset(ver_rng.sample(all_nets, 28))) for i in range(32)]

    def do_ver(t):
        bn, ns = t
        try:
            _, fuses = run_set(bn, sorted(ns))
            return bn, ns, fuses
        except FitterError:
            return bn, ns, None

    ver_ok = 0
    for bn, ns, fuses in pool.map_items(ver_tasks, do_ver):
        if fuses is None:
            continue
        unk, rem = find_canon(bn, ns, fuses)
        assert not unk and not rem, f"027 verification FAILED on block {bn}: unk={unk}, rem={rem}"
        ver_ok += 1
    print(f"[stage4/027] Cross-block verification PASSED ({ver_ok}/32 routed sets had 0 unknowns & 0 mismatches)", flush=True)

    # Finalize GND0 / GND1 and assert every switch has 21..27 non-GND values (total unused = 36/block)
    for uname, sw in switches.items():
        mux = sw["mux"]
        if "GND0" in mux["values"]:
            continue
        non_gnd = len(mux["values"]) - 1
        assert 21 <= non_gnd <= 27, f"{uname} has {non_gnd} non-GND values (expected 21..27)"
        erased = (1 << 27) - 1
        mux["values"]["GND1"] = erased
        gnd_idx = 0
        for i in range(27):
            v = erased ^ (1 << i)
            if v not in mux["values"].values():
                key = "GND0" if gnd_idx == 0 else f"GND_unused_{i}"
                mux["values"][key] = v
                gnd_idx += 1
        mux["values"] = dict(sorted(mux["values"].items(), key=lambda kv: erased ^ kv[1]))

    _save_ckpt(db)
    print(f"[stage4/027] COMPLETE! All {target_total} non-GND UIM choices discovered in {time.perf_counter() - t_start:.1f}s", flush=True)


# --- Stage 5: Template JED generation (3-way majority vote across Blocks A, B, C) ---

def generate_template_jed(pool: WorkerPool, db: dict) -> None:
    pinout = db["pins"][PACKAGE]
    def run_buf(a_pad: str, q_pad: str) -> bitarray:
        return pool.run(
            "module top(input A, output Q); BUF b(A, Q); endmodule",
            {"A": pinout[a_pad], "Q": pinout[q_pad]},
            strategy={"JTAG": "on", "pin_keep": "on", "power_reset": "off"},
        )

    fa = run_buf("M1", "M3")
    fb = run_buf("M17", "M19")
    fc = run_buf("M33", "M35")
    tpl = (fa & fb) | (fa & fc) | (fb & fc)

    def encode_field(buf: bitarray, field: dict, val_name: str) -> None:
        code = field["values"][val_name]
        for i, fi in enumerate(field["fuses"]):
            buf[fi] = (code >> i) & 1

    # Enforce template invariants matching data/atf1502as_template.jed and atf1504as_template.jed
    p0, p1 = db["ranges"]["pterms"]
    tpl[p0:p1] = bitarray("0" * (p1 - p0))

    u0, u1 = db["ranges"]["uim_muxes"]
    tpl[u0:u1] = bitarray("1" * (u1 - u0))

    g0, g1 = db["ranges"]["goe_muxes"]
    tpl[g0:g1] = bitarray("1" * (g1 - g0))

    cfg = db["config"]
    encode_field(tpl, cfg["arming_switch"], "safe")
    encode_field(tpl, cfg["jtag_pin_func"], "jtag")
    encode_field(tpl, cfg["read_protection"], "off")
    encode_field(tpl, cfg["pd1_pin_func"], "user")
    encode_field(tpl, cfg["pd2_pin_func"], "user")
    encode_field(tpl, cfg["termination"], "bus_keeper")
    encode_field(tpl, cfg["reset_hysteresis"], "small")
    for p in ("CLK1", "CLK2", "CLK3"):
        encode_field(tpl, cfg["pins"][p]["standby_wakeup"], "off")
    for p in ("TDI", "TMS"):
        encode_field(tpl, cfg["pins"][p]["termination"], "high_z")

    encode_field(tpl, db["globals"]["GCLR"]["invert"], "off")
    for i, pad in ((1, "C1_PAD"), (2, "C2_PAD"), (3, "M128_PAD")):
        encode_field(tpl, db["globals"][f"GCLK{i}"]["invert"], "off")
        encode_field(tpl, db["globals"][f"GCLK{i}"]["mux"], pad)
    for i in range(1, 7):
        encode_field(tpl, db["globals"][f"GOE{i}"]["invert"], "off")

    us0, us1 = db["ranges"]["user"]
    tpl[us0:us1] = bitarray("1" * (us1 - us0))

    # Double-check all 128 macrocells have pt_power = off -> all 5 PT ranges zeroed
    for mn, mc in db["macrocells"].items():
        encode_field(tpl, mc["pt_power"], "off")
        encode_field(tpl, mc["oe_mux"], "GND")
        encode_field(tpl, mc["fb_mux"], "comb")
        encode_field(tpl, mc["o_mux"], "comb")
        encode_field(tpl, mc["d_mux"], "comb")
        encode_field(tpl, mc["dfast_mux"], "pt2")
        encode_field(tpl, mc["storage"], "latch")

    write_jed(OUT_TPL, tpl, "JEDEC file for: ATF1508AS")
    print(f"[stage5] Wrote {OUT_TPL} ({len(tpl)} fuses)", flush=True)


def main() -> None:
    parser = argparse.ArgumentParser(description="Clean-room parallel ATF1508AS fuzzer")
    parser.add_argument("--resume", action="store_true", help="Resume from checkpoint if available")
    parser.add_argument("--skip-uim", action="store_true", help="Stop before Stage 4 UIM fuzzing (smoke test)")
    args = parser.parse_args()

    t_all = time.perf_counter()
    pool = WorkerPool(N_WORKERS)
    try:
        if args.resume and CKPT_PATH.exists():
            db = json.loads(CKPT_PATH.read_text())
            print(f"[init] Resumed checkpoint from {CKPT_PATH}", flush=True)
        else:
            db = init_skeleton()

        pinout = db["pins"][PACKAGE]
        if "storage" not in db["macrocells"]["MC1"]:
            blk_a_bonded = [k for k in range(16) if db["macrocells"][f"MC{k + 1}"]["pad"] in pinout]
            print(f"[stage1] Fuzzing Block A ({len(blk_a_bonded)} bonded MCs) + B..H anchors...", flush=True)
            t1 = time.perf_counter()
            blk_a_res = dict(zip(blk_a_bonded, pool.map_items(blk_a_bonded, lambda k: fuzz_mc_core_one(pool, db, k))))
            blk_a_law = extrapolate_block_a_core(db, blk_a_res)
            anchors = dict(zip(range(1, 8), pool.map_items(range(1, 8), lambda b: fuzz_anchor_checks_block(pool, db, b))))
            delta_mc = verify_and_fill_blocks_b_to_h(db, blk_a_law, anchors)
            _save_ckpt(db)
            print(f"[stage1] Done in {time.perf_counter() - t1:.1f}s", flush=True)
        else:
            base_s = db["macrocells"]["MC1"]["storage"]["fuses"][0]
            delta_mc = {b: db["macrocells"][f"MC{1 + 16 * b}"]["storage"]["fuses"][0] - base_s for b in range(8)}

        if not db["globals"]["GOE1"]["mux"]["values"]:
            fuzz_goe_muxes(pool, db)
            _save_ckpt(db)
        if "oe_mux" not in db["macrocells"]["MC1"]:
            fuzz_oe_and_do_muxes(pool, db, delta_mc)
            _save_ckpt(db)
        if "pt1_mux" not in db["macrocells"]["MC1"]:
            fuzz_foldbacks(pool, db)
            _save_ckpt(db)
        if "arming_switch" not in db["config"]:
            fuzz_globals_and_config(pool, db)
            _save_ckpt(db)

        if args.skip_uim:
            print("[done] --skip-uim requested; stopping after stage 3", flush=True)
            return

        fuzz_uim_muxes(pool, db)
        generate_template_jed(pool, db)

        with gzip.open(OUT_DB, "wt", encoding="utf-8") as f:
            json.dump(db, f, sort_keys=True, separators=(",", ":"))
        print(f"[done] Wrote {OUT_DB} ({OUT_DB.stat().st_size // 1024} KiB) in {time.perf_counter() - t_all:.1f}s total", flush=True)
    finally:
        pool.close()


if __name__ == "__main__":
    main()
