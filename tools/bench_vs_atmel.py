#!/usr/bin/env python3
"""Head-to-head benchmark comparing `atf15xx-fitter` against Atmel's `fit1502.exe`."""

import os
import re
import shutil
import signal
import subprocess
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
VENDOR = ROOT / "vendor"
_sp_env = os.environ.get("ATF_SCRATCHPAD")
SP = None
if _sp_env:
    _cand_sp = Path(_sp_env)
    if _cand_sp.exists() and _cand_sp.stat().st_uid == os.getuid():
        SP = _cand_sp

# Set up isolated paths without touching $SP/fit or $SP/wineprefix
ATF_YOSYS_DST = VENDOR / "atf15xx_yosys_ref"
if SP is not None:
    ATF_YOSYS_SRC = SP / "tools" / "atf15xx_yosys"
    if ATF_YOSYS_SRC.exists() and not ATF_YOSYS_DST.exists():
        os.makedirs(ATF_YOSYS_DST, exist_ok=True)
        for fname in ["cells.lib", "techmap.v"]:
            shutil.copy2(ATF_YOSYS_SRC / fname, ATF_YOSYS_DST / fname)

ENV = os.environ.copy()
if SP is not None:
    _extra_path = [
        str(p) for p in (SP / "tools/wine/usr/bin", SP / "tools/ys/usr/bin") if p.exists()
    ]
    _extra_ld = [
        str(p)
        for p in (SP / "tools/wine/usr/lib", SP / "tools/wine/usr/lib32", SP / "tools/ys/usr/lib")
        if p.exists()
    ]
    if _extra_path:
        ENV["PATH"] = ":".join(_extra_path + [ENV.get("PATH", "")])
    if _extra_ld:
        ENV["LD_LIBRARY_PATH"] = ":".join(_extra_ld + [ENV.get("LD_LIBRARY_PATH", "")])
ENV["WINEPREFIX"] = os.environ.get("ATF_WINEPREFIX", str(VENDOR / "wineprefix"))
ENV["WINEDLLOVERRIDES"] = "mscoree,mshtml="
ENV["WINEDEBUG"] = "-all"
ENV.pop("DISPLAY", None)

OUR_BIN = ROOT / "target" / "release" / "atf15xx-fitter"
PLDFIT_DIR = Path(os.environ.get("ATF_PLDFIT_DIR", str(VENDOR / "pldfit")))
# Put work dir inside drive_c so Win32 MSVCRT tmpnam() (`\*.tmp`) writes to writable `C:\` instead of `Z:\` (`/`)!
BENCH_WORK = Path(ENV["WINEPREFIX"]) / "drive_c" / "bench_work"

DESIGNS = [
    {
        "name": "cnt16_ar_ce",
        "desc": "16-bit sync counter w/ async reset & CE",
        "jtag": True,
        "pins": {
            "clk": 43, "rst": 1, "ce": 2,
            **{f"q[{i}]": p for i, p in enumerate([4,5,6,8,9,11,12,14,16,17,18,19,20,21,24,25])},
        },
        "verilog": """
module cnt16_ar_ce (
    input  wire        clk,
    input  wire        rst,
    input  wire        ce,
    output reg  [15:0] q
);
    always @(posedge clk or posedge rst) begin
        if (rst) q <= 16'd0;
        else if (ce) q <= q + 16'd1;
    end
endmodule
""",
    },
    {
        "name": "alu4_74181",
        "desc": "4-bit arithmetic/logic unit (8 modes)",
        "jtag": True,
        "pins": {
            "a[0]": 4, "a[1]": 5, "a[2]": 6, "a[3]": 8,
            "b[0]": 9, "b[1]": 11, "b[2]": 12, "b[3]": 14,
            "op[0]": 16, "op[1]": 17, "op[2]": 18, "cin": 2,
            "y[0]": 24, "y[1]": 25, "y[2]": 26, "y[3]": 27, "cout": 28, "zero": 29,
        },
        "verilog": """
module alu4_74181 (
    input  wire [3:0] a,
    input  wire [3:0] b,
    input  wire [2:0] op,
    input  wire       cin,
    output reg  [3:0] y,
    output reg        cout,
    output wire       zero
);
    reg [4:0] tmp;
    always @(*) begin
        cout = 1'b0;
        tmp = 5'd0;
        case (op)
            3'd0: begin tmp = {1'b0, a} + {1'b0, b} + {4'd0, cin}; y = tmp[3:0]; cout = tmp[4]; end
            3'd1: begin tmp = {1'b0, a} + {1'b0, ~b} + {4'd0, cin}; y = tmp[3:0]; cout = tmp[4]; end
            3'd2: y = a & b;
            3'd3: y = a | b;
            3'd4: y = a ^ b;
            3'd5: y = ~(a ^ b);
            3'd6: y = {a[2:0], cin};
            3'd7: y = {cin, a[3:1]};
        endcase
    end
    assign zero = (y == 4'b0000);
endmodule
""",
    },
    {
        "name": "nes_mapper",
        "desc": "6502/NES mapper (bidir bus, banking, IRQ timer)",
        "jtag": True,
        "pins": {
            "clk": 43, "rst": 1, "cpu_rw": 2, "romsel_n": 44,
            "cpu_addr[0]": 4, "cpu_addr[1]": 5, "cpu_addr[2]": 6,
            "cpu_data[0]": 8, "cpu_data[1]": 9, "cpu_data[2]": 11, "cpu_data[3]": 12,
            "prg_bank[0]": 14, "prg_bank[1]": 16, "prg_bank[2]": 17, "prg_bank[3]": 18,
            "irq_n": 19,
        },
        "verilog": """
module nes_mapper (
    input  wire       clk,
    input  wire       rst,
    input  wire       cpu_rw,
    input  wire       romsel_n,
    input  wire [2:0] cpu_addr,
    inout  wire [3:0] cpu_data,
    output wire [3:0] prg_bank,
    output wire       irq_n
);
    reg [3:0] bank_reg;
    reg [5:0] timer;
    always @(posedge clk or posedge rst) begin
        if (rst) begin
            bank_reg <= 4'b0000;
            timer    <= 6'd0;
        end else begin
            timer <= timer + 6'd1;
            if (!romsel_n && !cpu_rw && cpu_addr == 3'b101)
                bank_reg <= cpu_data;
        end
    end
    wire read_en = !romsel_n && cpu_rw && (cpu_addr == 3'b101);
    assign cpu_data = read_en ? bank_reg : 4'bzzzz;
    assign prg_bank = cpu_addr[2] ? 4'b1111 : bank_reg;
    assign irq_n    = ~(timer == 6'b111111);
endmodule
""",
    },
    {
        "name": "spi_master",
        "desc": "8-bit SPI master w/ clock divider & FSM",
        "jtag": True,
        "pins": {
            "clk": 43, "rst": 1, "start": 2, "miso": 44,
            "tx_data[0]": 4, "tx_data[1]": 5, "tx_data[2]": 6, "tx_data[3]": 8,
            "tx_data[4]": 9, "tx_data[5]": 11, "tx_data[6]": 12, "tx_data[7]": 14,
            "rx_data[0]": 16, "rx_data[1]": 17, "rx_data[2]": 18, "rx_data[3]": 19,
            "rx_data[4]": 20, "rx_data[5]": 21, "rx_data[6]": 24, "rx_data[7]": 25,
            "sck": 26, "mosi": 27, "cs_n": 28, "busy": 29,
        },
        "verilog": """
module spi_master (
    input  wire       clk,
    input  wire       rst,
    input  wire       start,
    input  wire       miso,
    input  wire [7:0] tx_data,
    output wire [7:0] rx_data,
    output reg        sck,
    output wire       mosi,
    output reg        cs_n,
    output reg        busy
);
    reg [7:0] shreg;
    reg [2:0] bit_cnt;
    reg [1:0] div_cnt;

    assign mosi = shreg[7];
    assign rx_data = shreg;

    always @(posedge clk or posedge rst) begin
        if (rst) begin
            shreg   <= 8'd0;
            bit_cnt <= 3'd0;
            div_cnt <= 2'd0;
            sck     <= 1'b0;
            cs_n    <= 1'b1;
            busy    <= 1'b0;
        end else if (!busy) begin
            sck  <= 1'b0;
            cs_n <= 1'b1;
            if (start) begin
                shreg   <= tx_data;
                bit_cnt <= 3'd7;
                div_cnt <= 2'd0;
                cs_n    <= 1'b0;
                busy    <= 1'b1;
            end
        end else begin
            div_cnt <= div_cnt + 2'd1;
            if (div_cnt == 2'd1) begin
                sck <= 1'b1;
            end else if (div_cnt == 2'd3) begin
                sck   <= 1'b0;
                shreg <= {shreg[6:0], miso};
                if (bit_cnt == 3'd0) begin
                    busy <= 1'b0;
                    cs_n <= 1'b1;
                end else begin
                    bit_cnt <= bit_cnt - 3'd1;
                end
            end
        end
    end
endmodule
""",
    },
    {
        "name": "uart_tx_8n1",
        "desc": "8N1 UART transmitter w/ 4-bit prescaler",
        "jtag": True,
        "pins": {
            "clk": 43, "rst": 1, "wr": 2,
            "din[0]": 4, "din[1]": 5, "din[2]": 6, "din[3]": 8,
            "din[4]": 9, "din[5]": 11, "din[6]": 12, "din[7]": 14,
            "txd": 24, "busy": 25,
        },
        "verilog": """
module uart_tx_8n1 (
    input  wire       clk,
    input  wire       rst,
    input  wire       wr,
    input  wire [7:0] din,
    output wire       txd,
    output reg        busy
);
    reg [8:0] frame;
    reg [3:0] bit_left;
    reg [3:0] baud_div;

    assign txd = busy ? frame[0] : 1'b1;

    always @(posedge clk or posedge rst) begin
        if (rst) begin
            frame    <= 9'h1ff;
            bit_left <= 4'd0;
            baud_div <= 4'd0;
            busy     <= 1'b0;
        end else if (!busy) begin
            if (wr) begin
                frame    <= {din, 1'b0};
                bit_left <= 4'd9;
                baud_div <= 4'd0;
                busy     <= 1'b1;
            end
        end else begin
            baud_div <= baud_div + 4'd1;
            if (baud_div == 4'd15) begin
                frame <= {1'b1, frame[8:1]};
                if (bit_left == 4'd0)
                    busy <= 1'b0;
                else
                    bit_left <= bit_left - 4'd1;
            end
        end
    end
endmodule
""",
    },
    {
        "name": "mc1_wide_dec",
        "desc": "11-term address decoder locked to MC1 (Pin 4)",
        "jtag": True,
        "pins": {
            "a[0]": 5, "a[1]": 6, "a[2]": 8, "a[3]": 9, "a[4]": 11, "a[5]": 12,
            "a[6]": 14, "a[7]": 16, "a[8]": 17, "a[9]": 18, "a[10]": 19,
            "cs_out": 4,
        },
        "verilog": """
module mc1_wide_dec (
    input  wire [10:0] a,
    output wire        cs_out
);
    assign cs_out =
        (a[0]  & ~a[1]  & a[3])  |
        (a[1]  & ~a[2]  & a[4])  |
        (a[2]  & ~a[3]  & a[5])  |
        (a[3]  & ~a[4]  & a[6])  |
        (a[4]  & ~a[5]  & a[7])  |
        (a[5]  & ~a[6]  & a[8])  |
        (a[6]  & ~a[7]  & a[9])  |
        (a[7]  & ~a[8]  & a[10]) |
        (a[8]  & ~a[9]  & a[0])  |
        (a[9]  & ~a[10] & a[1])  |
        (a[10] & ~a[0]  & a[2]);
endmodule
""",
    },
    {
        "name": "foldback_mux_dec",
        "desc": "Guarded 8-way event decoder + bus strobe",
        "jtag": True,
        "pins": {
            "en0": 4, "en1": 5, "s0": 6, "s1": 8, "s2": 9,
            "irq[0]": 11, "irq[1]": 12, "irq[2]": 14, "irq[3]": 16,
            "irq[4]": 17, "irq[5]": 18, "irq[6]": 19, "irq[7]": 20,
            "alert": 24,
        },
        "verilog": """
module foldback_mux_dec (
    input  wire       en0,
    input  wire       en1,
    input  wire       s0,
    input  wire       s1,
    input  wire       s2,
    input  wire [7:0] irq,
    output wire       alert
);
    assign alert = (en0 & en1 & (|irq)) | (s0 & s1 & s2);
endmodule
""",
    },
    {
        "name": "dense36_doubled",
        "desc": "24 comb outputs + 12 buried FFs on 32-MC 1502",
        "jtag": False,
        "pins": {
            "clk": 43,
            "x[0]": 1, "x[1]": 2, "x[2]": 44, "x[3]": 4, "x[4]": 5, "x[5]": 6, "x[6]": 7, "x[7]": 8,
            **{f"y[{i}]": p for i, p in enumerate([
                9,11,12,13,14,16,17,18,19,20,21,24,25,26,27,28,29,31,32,33,34,36,37,38
            ])},
        },
        "verilog": """
module dense36_doubled (
    input  wire        clk,
    input  wire [7:0]  x,
    output wire [23:0] y
);
    reg [11:0] r;
    always @(posedge clk) begin
        r[0]  <= x[0] & x[1];
        r[1]  <= x[1] & r[0];
        r[2]  <= x[2] & r[1];
        r[3]  <= x[3] & r[2];
        r[4]  <= x[4] & r[3];
        r[5]  <= x[5] & r[4];
        r[6]  <= x[6] & r[5];
        r[7]  <= x[7] & r[6];
        r[8]  <= x[0] & r[7];
        r[9]  <= x[1] & r[8];
        r[10] <= x[2] & r[9];
        r[11] <= x[3] & r[10];
    end
    genvar i;
    generate
        for (i = 0; i < 24; i = i + 1) begin : gen_y
            assign y[i] = x[i % 8] & r[i % 12];
        end
    endgenerate
endmodule
""",
    },
]


def parse_atmel_fit(fit_path: Path, jed_path: Path):
    if not jed_path.exists() or not fit_path.exists():
        return None
    txt = fit_path.read_text(encoding="latin-1", errors="replace")
    if "End fitter, Design FITS" not in txt:
        return None
    mc_m = re.search(r"Total Macro cells used\s+(\d+)/(\d+)", txt, re.I)
    pt_m = re.search(r"Total Pts\s+(\d+)", txt, re.I)
    uim_total = sum(int(m.group(1)) for m in re.finditer(r"^[A-H]:.*?(\d+)/40\(", txt, re.M))
    if not mc_m:
        return None
    return {
        "mcs": int(mc_m.group(1)),
        "pts": int(pt_m.group(1)) if pt_m else 0,
        "uim": uim_total,
    }


def parse_our_fit(fit_path: Path):
    txt = fit_path.read_text()
    mc_m = re.search(r"Macrocells:\s*(\d+)/(\d+)", txt)
    pt_m = re.search(r"Active Product Terms:\s*(\d+)", txt)
    tpd_m = re.search(r"Worst Combinational tPD:\s*([0-9.]+)\s*ns", txt)
    fmax_m = re.search(r"Estimated Max Clock:\s*([0-9.]+)\s*MHz", txt)
    uim_total = 0
    flb_total = 0
    cas_total = 0
    for line in txt.splitlines():
        bm = re.match(r"^\s+[A-H]\s+\d+/16\s+(\d+)/40\s+(\d+)/16\s+(\d+)", line)
        if bm:
            uim_total += int(bm.group(1))
            flb_total += int(bm.group(2))
            cas_total += int(bm.group(3))
    return {
        "mcs": int(mc_m.group(1)),
        "pts": int(pt_m.group(1)),
        "uim": uim_total,
        "flb": flb_total,
        "cas": cas_total,
        "tpd": float(tpd_m.group(1)) if tpd_m else 0.0,
        "fmax": float(fmax_m.group(1)) if fmax_m else None,
    }


def _ys_quote(val) -> str:
    s = str(val)
    if "\n" in s or "\r" in s or "\x00" in s:
        raise ValueError(f"invalid control character in Yosys path: {s!r}")
    return '"' + s.replace("\\", "\\\\").replace('"', '\\"') + '"'


def run_atmel_flow(d, work_dir: Path, max_opt: bool, tech: str = "ATF1502AS", pkg: str = "PLCC44"):
    name = d["name"]
    v_file = work_dir / f"{name}.v"
    v_file.write_text(d["verilog"])
    cells_lib = ATF_YOSYS_DST / "cells.lib"
    techmap_v = ATF_YOSYS_DST / "techmap.v"
    edif_file = work_dir / f"{name}.edif"

    abc_exe = (SP / "tools/ys/usr/bin/abc") if SP is not None else None
    abc_cmd = (
        f"abc -exe {_ys_quote(abc_exe)} -liberty {_ys_quote(cells_lib)}"
        if abc_exe is not None and abc_exe.exists()
        else f"abc -liberty {_ys_quote(cells_lib)}"
    )
    ys_exact = "\n".join([
        f"read_liberty -lib {_ys_quote(cells_lib)}",
        f"read_verilog {_ys_quote(v_file)}",
        "tribuf",
        "synth -flatten -noabc -auto-top",
        f"techmap -map {_ys_quote(techmap_v)} -D skip_DFFE_XX_",
        "simplemap",
        f"dfflibmap -liberty {_ys_quote(cells_lib)}",
        abc_cmd,
        "iopadmap -bits -inpad INBUF Q:A -outpad BUF A:Q -toutpad TRI ENA:A:Q -tinoutpad bibuf EN:Q:A:PAD",
        "clean",
        "hierarchy",
        "splitnets -format _",
        "rename -wire -suffix _reg t:*DFF*",
        "rename -wire -suffix _comb",
        r"delete t:$scopeinfo",
        f"write_edif -lsbidx {_ys_quote(edif_file)}",
    ])
    ys_script = work_dir / f"{name}_atmel.ys"
    ys_script.write_text(ys_exact + "\n")
    subprocess.run(["yosys", "-q", "-s", str(ys_script)], cwd=work_dir, env=ENV, check=True)

    pin_lines = [f'CHIP "{name}" ASSIGNED TO AN {pkg}']
    for sig, pnum in d["pins"].items():
        m = re.match(r"^([A-Za-z0-9_]+)\[(\d+)\]$", sig)
        if m:
            # Atmel EDIF -lsbidx flattens `bus[k]` to `bus_k`
            pin_lines.append(f"{m.group(1)}_{m.group(2)} : {pnum}")
        else:
            pin_lines.append(f"{sig} : {pnum}")
    (work_dir / f"{name}.pin").write_text("\n".join(pin_lines) + "\n")

    fit_exe = f"fit{tech[3:7]}.exe"
    for fname in [fit_exe, "edf2pla.exe", "fuseasm.exe", "aprim.lib", "atmel.std"]:
        src_f = PLDFIT_DIR / fname
        if src_f.exists():
            shutil.copy2(src_f, work_dir / fname)

    jed_out = work_dir / f"{name}.jed"
    fit_out = work_dir / f"{name}.fit"
    for f in [jed_out, fit_out]:
        if f.exists():
            f.unlink()

    win_exe = f"C:\\bench_work\\{work_dir.name}\\{fit_exe}"
    cmd = [
        "wine", win_exe,
        "-silent",
        "-i", f"{name}.edif",
        "-ifmt", "edif",
        "-o", f"{name}.jed",
        "-lib", "aprim.lib",
        "-tech", tech,
        "-device", pkg,
        "-tpd", "10",
        "-preassign", "keep",
        "-strategy", "JTAG", "on" if d["jtag"] else "off",
    ]
    if max_opt:
        cmd.extend([
            "-strategy", "optimize", "on",
            "-strategy", "XOR_Synthesis", "on",
            "-strategy", "Foldback_Logic", "on",
            "-strategy", "Cascade_Logic", "on",
            "-strategy", "logic_doubling", "on",
        ])

    t0 = time.perf_counter()
    proc = subprocess.Popen(
        cmd,
        cwd=work_dir,
        env=ENV,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        start_new_session=True,
    )
    try:
        proc.wait(timeout=15.0)
    except subprocess.TimeoutExpired:
        dt_ms = (time.perf_counter() - t0) * 1000.0
        try:
            os.killpg(proc.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        proc.wait()
        return "TIMEOUT", dt_ms
    dt_ms = (time.perf_counter() - t0) * 1000.0
    parsed = parse_atmel_fit(fit_out, jed_out)
    return parsed, dt_ms


def run_our_flow(
    d,
    work_dir: Path,
    tech: str = "ATF1502AS",
    pkg: str = "PLCC44",
    optimize_speed: bool = False,
):
    name = d["name"]
    v_file = work_dir / f"{name}.v"
    v_file.write_text(d["verilog"])
    json_file = work_dir / f"{name}.json"
    pin_file = work_dir / f"{name}.pin"
    jed_file = work_dir / f"{name}.jed"
    fit_file = work_dir / f"{name}.fit"

    pin_file.write_text("\n".join(f"{k} = {v}" for k, v in d["pins"].items()) + "\n")
    synth_script = ROOT / "yosys" / "synth_atf15xx.ys"
    ys_ours = work_dir / f"{name}_ours.ys"
    ys_ours.write_text(
        "\n".join([
            f"read_verilog {_ys_quote(v_file)}",
            synth_script.read_text().rstrip("\n"),
            f"write_json {_ys_quote(json_file)}",
        ])
        + "\n"
    )
    subprocess.run(
        ["yosys", "-q", "-s", str(ys_ours)],
        cwd=work_dir,
        env=ENV,
        check=True,
    )

    cmd = [
        str(OUR_BIN),
        "-i", str(json_file),
        "-d", tech,
        "-p", pkg,
        "--pins", str(pin_file),
        "--jtag", "on" if d["jtag"] else "off",
        "-preassign", "keep",
        "-o", str(jed_file),
        "--report", str(fit_file),
    ]
    if optimize_speed:
        cmd.extend(["-O", "speed"])
    t0 = time.perf_counter()
    proc = subprocess.run(cmd, env=ENV, capture_output=True, text=True)
    dt_ms = (time.perf_counter() - t0) * 1000.0
    if proc.returncode != 0:
        return None, dt_ms, proc.stderr.strip()
    return parse_our_fit(fit_file), dt_ms, ""


# Multi-block ATF1508AS benchmark designs (exceeding ATF1504AS 64-MC capacity)
DESIGNS_1508 = [
    {
        "name": "pwm4_spi_soc",
        "desc": "4-ch 8-bit PWM + prescaler + timebase + 10-bit SPI slave on PLCC84",
        "tech": "ATF1508AS",
        "pkg": "PLCC84",
        "jtag": True,
        "pins": {
            "clk": 83, "rst": 1, "sck": 2, "cs_n": 84, "mosi": 4,
            "pwm[0]": 12, "pwm[1]": 22, "pwm[2]": 31, "pwm[3]": 41,
            "irq": 73,
        },
        "verilog": """
module pwm4_spi_soc (
    input  wire       clk,
    input  wire       rst,
    input  wire       sck,
    input  wire       cs_n,
    input  wire       mosi,
    output reg  [3:0] pwm,
    output reg        irq
);
    reg [3:0] presc;
    reg [7:0] cnt;
    reg [7:0] duty0, duty1, duty2, duty3;
    reg [9:0] spi_shift;
    reg [3:0] spi_cnt;

    wire [9:0] spi_next = {spi_shift[8:0], mosi};

    always @(posedge sck or posedge rst) begin
        if (rst) begin
            spi_shift <= 10'd0;
            spi_cnt   <= 4'd0;
            duty0 <= 8'd0;
            duty1 <= 8'd0;
            duty2 <= 8'd0;
            duty3 <= 8'd0;
        end else if (!cs_n) begin
            spi_shift <= spi_next;
            if (spi_cnt == 4'd9) begin
                spi_cnt <= 4'd0;
                case (spi_next[9:8])
                    2'd0: duty0 <= spi_next[7:0];
                    2'd1: duty1 <= spi_next[7:0];
                    2'd2: duty2 <= spi_next[7:0];
                    2'd3: duty3 <= spi_next[7:0];
                endcase
            end else begin
                spi_cnt <= spi_cnt + 4'd1;
            end
        end
    end

    always @(posedge clk or posedge rst) begin
        if (rst) begin
            presc <= 4'd0;
            cnt   <= 8'd0;
            pwm   <= 4'd0;
            irq   <= 1'b0;
        end else begin
            presc <= presc + 4'd1;
            if (&presc) begin
                cnt <= cnt + 8'd1;
                pwm[0] <= (cnt < duty0);
                pwm[1] <= (cnt < duty1);
                pwm[2] <= (cnt < duty2);
                pwm[3] <= (cnt < duty3);
                irq <= (&cnt);
            end
        end
    end
endmodule
""",
    },
    {
        "name": "quad_cnt16_bus",
        "desc": "Quad 16-bit timer bank + 8-bit tri-state byte-readback bus + 4 TC outs on TQFP100",
        "tech": "ATF1508AS",
        "pkg": "TQFP100",
        "jtag": True,
        "pins": {
            "clk": 87, "rst": 89, "oe_n": 88,
            "en[0]": 2, "en[1]": 1, "en[2]": 100, "en[3]": 99,
            "sel[0]": 14, "sel[1]": 13, "sel[2]": 12,
            "dout[0]": 25, "dout[1]": 24, "dout[2]": 23, "dout[3]": 22,
            "dout[4]": 37, "dout[5]": 36, "dout[6]": 35, "dout[7]": 33,
            "tc[0]": 40, "tc[1]": 52, "tc[2]": 63, "tc[3]": 75,
        },
        "verilog": """
module quad_cnt16_bus (
    input  wire       clk,
    input  wire       rst,
    input  wire       oe_n,
    input  wire [3:0] en,
    input  wire [2:0] sel,
    output wire [7:0] dout,
    output wire [3:0] tc
);
    reg [15:0] c0, c1, c2, c3;

    always @(posedge clk or posedge rst) begin
        if (rst) begin
            c0 <= 16'd0;
            c1 <= 16'd0;
            c2 <= 16'd0;
            c3 <= 16'd0;
        end else begin
            if (en[0]) c0 <= c0 + 16'd1;
            if (en[1]) c1 <= c1 + 16'd1;
            if (en[2]) c2 <= c2 + 16'd1;
            if (en[3]) c3 <= c3 + 16'd1;
        end
    end

    reg [7:0] mux;
    always @* begin
        case (sel)
            3'd0: mux = c0[7:0];
            3'd1: mux = c0[15:8];
            3'd2: mux = c1[7:0];
            3'd3: mux = c1[15:8];
            3'd4: mux = c2[7:0];
            3'd5: mux = c2[15:8];
            3'd6: mux = c3[7:0];
            3'd7: mux = c3[15:8];
        endcase
    end

    assign dout = oe_n ? 8'hzz : mux;
    assign tc = {&c3, &c2, &c1, &c0};
endmodule
""",
    },
    {
        "name": "cnt64_ar_ce",
        "desc": "64-bit sync counter w/ async reset & CE on PLCC84",
        "tech": "ATF1508AS",
        "pkg": "PLCC84",
        "jtag": False,
        "pins": {
            "clk": 83, "rst": 1, "ce": 2,
            **{
                f"q[{i}]": p
                for i, p in enumerate([
                    4, 5, 6, 8, 9, 10, 11, 12, 14, 15, 16, 17, 18, 20, 21, 22,
                    23, 24, 25, 27, 28, 29, 30, 31, 33, 34, 35, 36, 37, 39, 40, 41,
                    44, 45, 46, 48, 49, 50, 51, 52, 54, 55, 56, 57, 58, 60, 61, 62,
                    63, 64, 65, 67, 68, 69, 70, 71, 73, 74, 75, 76, 77, 79, 80, 81,
                ])
            },
        },
        "verilog": """
module cnt64_ar_ce (
    input  wire        clk,
    input  wire        rst,
    input  wire        ce,
    output reg  [63:0] q
);
    always @(posedge clk or posedge rst) begin
        if (rst) q <= 64'd0;
        else if (ce) q <= q + 64'd1;
    end
endmodule
""",
    },
    {
        "name": "shift_alu48",
        "desc": "48-bit loadable shift/up-counter + parity on PQFP160",
        "tech": "ATF1508AS",
        "pkg": "PQFP160",
        "jtag": True,
        "pins": {
            "clk": 139, "rst": 141, "en": 140, "mode": 142, "sin": 160,
            **{
                f"q[{i}]": p
                for i, p in enumerate([
                    159, 158, 153, 152, 151, 150, 149, 147, 146, 145, 144, 21,
                    20, 19, 18, 16, 15, 14, 13, 12, 11, 10, 41, 33,
                    31, 30, 29, 28, 27, 25, 24, 23, 59, 58, 57, 56,
                    54, 53, 52, 51, 50, 49, 48, 43, 62, 63, 64, 65,
                ])
            },
            "nz": 67,
        },
        "verilog": """
module shift_alu48 (
    input  wire        clk,
    input  wire        rst,
    input  wire        en,
    input  wire        mode,
    input  wire        sin,
    output reg  [47:0] q,
    output wire        nz
);
    always @(posedge clk or posedge rst) begin
        if (rst) q <= 48'd0;
        else if (en) begin
            if (mode) q <= q + 48'd1;
            else q <= {q[46:0], sin};
        end
    end
    assign nz = |q;
endmodule
""",
    },
]


def main():
    if BENCH_WORK.exists():
        shutil.rmtree(BENCH_WORK)
    BENCH_WORK.mkdir(parents=True)

    # Start persistent wineserver detached so it doesn't hold stdout/stderr pipes open
    subprocess.Popen(
        ["wineserver", "-p300"],
        env=ENV,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        start_new_session=True,
    )
    time.sleep(0.3)

    def fmt(r, t):
        if r == "TIMEOUT":
            return f"TIMEOUT (>{t/1000:.0f}s)"
        if r is None:
            return f"FAIL ({t:.0f}ms)"
        return f"{r['mcs']:>2}MC/{r['pts']:>2}PT/{r['uim']:>2}UIM {t:>4.0f}ms"

    speed_rows = []
    speed_targets = {
        "alu4_74181",
        "foldback_mux_dec",
        "mc1_wide_dec",
        "spi_master",
        "uart_tx_8n1",
        "pwm4_spi_soc",
        "quad_cnt16_bus",
        "shift_alu48",
    }

    print(f"{'Design':<18} | {'fit1502 (default)':<22} | {'fit1502 (max-opt)':<22} | {'atf15xx-fitter (ours)':<24}")
    print("-" * 95)

    for d in DESIGNS:
        d_def = BENCH_WORK / (d["name"] + "_atmel_def")
        d_opt = BENCH_WORK / (d["name"] + "_atmel_opt")
        d_our = BENCH_WORK / (d["name"] + "_ours")
        for p in [d_def, d_opt, d_our]:
            p.mkdir(parents=True)

        r_def, t_def = run_atmel_flow(d, d_def, False)
        r_opt, t_opt = run_atmel_flow(d, d_opt, True)
        r_our, t_our, err_our = run_our_flow(d, d_our)

        s_our = fmt(r_our, t_our) if r_our else f"FAIL: {err_our}"
        print(f"{d['name']:<18} | {fmt(r_def, t_def):<22} | {fmt(r_opt, t_opt):<22} | {s_our:<24}")
        if d["name"] in speed_targets and r_our:
            d_spd = BENCH_WORK / (d["name"] + "_ours_speed")
            d_spd.mkdir(parents=True)
            r_spd, t_spd, err_spd = run_our_flow(d, d_spd, optimize_speed=True)
            speed_rows.append((d["name"], "ATF1502AS", r_our, r_spd, err_spd))

    if (PLDFIT_DIR / "fit1508.exe").exists() and (ROOT / "data" / "atf1508as.json.gz").exists():
        print()
        print(f"{'Design (1508AS)':<18} | {'fit1508 (default)':<22} | {'fit1508 (max-opt)':<22} | {'atf15xx-fitter (ours)':<24}")
        print("-" * 95)
        for d in DESIGNS_1508:
            d_def = BENCH_WORK / (d["name"] + "_atmel_def")
            d_opt = BENCH_WORK / (d["name"] + "_atmel_opt")
            d_our = BENCH_WORK / (d["name"] + "_ours")
            for p in [d_def, d_opt, d_our]:
                p.mkdir(parents=True)

            r_def, t_def = run_atmel_flow(d, d_def, False, tech=d["tech"], pkg=d["pkg"])
            r_opt, t_opt = run_atmel_flow(d, d_opt, True, tech=d["tech"], pkg=d["pkg"])
            r_our, t_our, err_our = run_our_flow(d, d_our, tech=d["tech"], pkg=d["pkg"])

            s_our = fmt(r_our, t_our) if r_our else f"FAIL: {err_our}"
            print(f"{d['name']:<18} | {fmt(r_def, t_def):<22} | {fmt(r_opt, t_opt):<22} | {s_our:<24}")
            if d["name"] in speed_targets and r_our:
                d_spd = BENCH_WORK / (d["name"] + "_ours_speed")
                d_spd.mkdir(parents=True)
                r_spd, t_spd, err_spd = run_our_flow(
                    d, d_spd, tech=d["tech"], pkg=d["pkg"], optimize_speed=True
                )
                speed_rows.append((d["name"], d["tech"], r_our, r_spd, err_spd))

    if speed_rows:
        def fmt_spd(r):
            tpd_s = f"{r['tpd']:.1f}ns" if r["tpd"] > 0 else "—"
            fmax_s = f"{r['fmax']:.1f}MHz" if r["fmax"] is not None else "—"
            return f"{r['mcs']:>2}MC/{r['flb']:>2}FLB/{r['cas']:>2}CAS  tPD={tpd_s:<6} Fmax={fmax_s}"

        print()
        print(f"{'Design (Speed -10)':<18} | {'Device':<9} | {'-O area (default)':<34} | {'-O speed (--optimize-speed)':<34}")
        print("-" * 105)
        for name, tech, r_area, r_spd, err_spd in speed_rows:
            s_spd = fmt_spd(r_spd) if r_spd else f"FAIL: {err_spd}"
            print(f"{name:<18} | {tech:<9} | {fmt_spd(r_area):<34} | {s_spd:<34}")


if __name__ == "__main__":
    main()
