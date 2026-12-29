# atf15xx-fitter

Open-source place-and-route fitter in Rust for Microchip (formerly Atmel) **ATF15xx** CPLDs (`ATF1502AS` and `ATF1504AS`, including `ASV` 3.3 V and `ASL` low-power variants, with `ATF1508AS` SVF support and fuzzer scaffolding).

## Features

- **Dual Input Front-Ends:**
  - **Yosys JSON** (`write_json`) with companion synthesis script [`yosys/synth_atf15xx.ys`](yosys/synth_atf15xx.ys)
  - **Berkeley PLA & WinCUPL / Open-ABEL `.tt2`** (`.i/.o/.p/.ilb/.ob/.phase`, `#$ PINS`, `#$ NODES`, `.D/.T/.L/.C/.CE/.AR/.AP/.OE/.Q/.PIN`)
- **CPLD-Aware Optimization & Packing:**
  - Bit-parallel ESPRESSO-style SOP minimization (exact unate-recursive Shannon tautology `EXPAND` + `IRREDUNDANT` + complementation)
  - 4-way hardware register & polarity synthesis (`D`, `~D`, `T`, `~T` via internal `ff_qn` XOR feedback and `xor_invert`)
  - Hardware `PT2`-XOR bi-decomposition (`XT = Sum ^ PT2`)
  - Intra-block De Morgan **Foldback NAND** (`PT1 -> MC.FLB`) prefix compression
  - Multi-macrocell **Cascade Chains** (up to 40 product terms across 8-MC half-blocks, with automatic overflow splitting when pin-locked at half-block boundaries)
  - **Logic Doubling** (co-packing buried 1-PT D-FFs onto `PT2` of combinational output macrocells + sharing input-only pins with buried macrocells)
  - Automatic promotion of high-fanout clocks, resets, and tri-state enables onto `GCLK1..3`, `GCLR`, and `GOE1..6`
- **Joint Placement & Sparse-UIM Routing:**
  - Bit-parallel 40-line UIM bipartite matcher (`u64` augmenting paths + Hall's Marriage Theorem conflict diagnostics) coupled with Simulated Annealing placement
- **Built-In Formal Self-Verification:**
  - Every generated `.jed` fuse map is independently decoded back through the hardware macrocell truth tables and checked for functional equivalence against the input netlist before writing to disk
- **Outputs:**
  - JEDEC JESD3-C (`.jed`) fuse maps with fuse and transmission checksums
  - JTAG ISC (`.svf`) programming vectors ready for `OpenOCD` (with safe row-512 JTAG-lock ordering)
  - Fitter utilization & datasheet Static Timing Analysis report (`.fit`)

## Quick Start

### 1. Verilog + Yosys Flow

```bash
yosys -p "read_verilog design.v; script yosys/synth_atf15xx.ys; write_json design.json"
cargo run --release -- -i design.json -d ATF1502AS -p PLCC44 --pins design.pin -o design.jed --svf design.svf
```

### 2. WinCUPL / PLA (`.tt2` / `.pla`) & Legacy `fit15xx` CLI Mode

`atf15xx-fitter` also accepts legacy `fit15xx.exe` flags for drop-in Makefile / WinCUPL integration:

```bash
atf15xx-fitter -i design.tt2 -device PLCC44 -tech ATF1502AS -preassign keep -strategy JTAG=on -o design.jed
```

## Pin Constraint File (`.pin`) Format

```text
# signal = pin_number [OPEN_DRAIN] [SLOW|FAST] [MC=n]
clk = 43
rst = 1
irq_n = 19 OPEN_DRAIN
data[0] = 8
```

## Acknowledgements

Device architecture, fuse map tables (`data/atf1502as.json.gz`, `data/atf1504as.json.gz`), and JTAG ISC specifications build upon [Project Bureau (`prjbureau`)](https://github.com/whitequark/prjbureau) by Catherine (whitequark) and contributors ([0BSD](data/LICENSE.prjbureau)).

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
