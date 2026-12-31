# atf15xx-fitter

Clean-room, open-source place-and-route fitter for Microchip (formerly Atmel) **ATF15xx** CPLDs (`ATF1502AS`, `ATF1504AS`, and `ATF1508AS`, including `ASV` 3.3 V and `ASL` low-power variants), written in pure **Rust** under the **Apache-2.0** license.

The ATF15xx series is one of the last in-production 5 V-tolerant JTAG-ISP CPLD families, historically dependent on 30-year-old proprietary Windows-only `fit15xx.exe` binaries. `atf15xx-fitter` replaces them with a native, cross-platform compiler featuring zero external solver dependencies, modern logic optimization and Simulated Annealing placement, and an independent bitstream equivalence verifier run automatically on every compile.

## Supported Devices & Packages

| Device | Macrocells | Logic Blocks | Fuse Count | JTAG IDCODE | Supported Packages |
| --- | ---: | ---: | ---: | --- | --- |
| `ATF1502AS` (`ASV`/`ASL`) | 32 | 2 (`A`–`B`) | 16,808 | `0x0150203F` | `PLCC44`, `TQFP44` |
| `ATF1504AS` (`ASV`/`ASL`) | 64 | 4 (`A`–`D`) | 34,192 | `0x0150403F` | `PLCC44`, `TQFP44`, `PLCC68`, `PLCC84`, `PQFP100`, `TQFP100` |
| `ATF1508AS` (`ASV`/`ASL`) | 128 | 8 (`A`–`H`) | 74,136 | `0x0150803F` | `PLCC84`, `PQFP100`, `TQFP100`, `PQFP160` |

## Benchmarks vs. Atmel `fit1502.exe` & `fit1508.exe`

Measured with [`tools/bench_vs_atmel.py`](tools/bench_vs_atmel.py) (end-to-end Verilog → Yosys → fitter, release build). Every `atf15xx-fitter` output also passes automatic `.jed` fuse-map decode and functional equivalence verification before reporting success.

### ATF1502AS (`PLCC44`)

| Design | `fit1502` (default) | `fit1502` (max-opt) | `atf15xx-fitter` (ours) |
| --- | --- | --- | --- |
| `cnt16_ar_ce` (16-bit counter w/ AR & CE) | `21 MC / 74 PT / 36 UIM` (3295 ms) | `17 MC / 32 PT / 32 UIM` (721 ms) | **`16 MC / 31 PT / 30 UIM`** (284 ms) |
| `alu4_74181` (8-mode 4-bit ALU) | `32 MC / 148 PT / 59 UIM` (785 ms) | `FAIL` (666 ms) | **`22 MC / 95 PT / 36 UIM`** (1795 ms) |
| `nes_mapper` (bidir bus, banking, IRQ timer) | `17 MC / 39 PT / 19 UIM` (623 ms) | `16 MC / 29 PT / 19 UIM` (519 ms) | **`15 MC / 22 PT / 19 UIM`** (386 ms) |
| `spi_master` (8-bit SPI + divider + FSM) | `20 MC / 69 PT / 35 UIM` (725 ms) | `20 MC / 69 PT / 35 UIM` (525 ms) | **`17 MC / 54 PT / 32 UIM`** (573 ms) |
| `uart_tx_8n1` (8N1 UART TX + prescaler) | `23 MC / 73 PT / 42 UIM` (673 ms) | `23 MC / 73 PT / 42 UIM` (575 ms) | **`19 MC / 68 PT / 36 UIM`** (689 ms) |
| `mc1_wide_dec` (11-PT decoder locked to `MC1`) | `4 MC / 13 PT / 13 UIM` (570 ms) | `FAIL` (472 ms) | **`3 MC / 12 PT / 12 UIM`** (739 ms) |
| `foldback_mux_dec` (guarded 8-way decoder) | `3 MC / 9 PT / 26 UIM` (522 ms) | `3 MC / 9 PT / 26 UIM` (471 ms) | **`2 MC / 7 PT / 13 UIM`** (194 ms) |
| `dense36_doubled` (24 outputs + 12 buried FFs) | `36 MC / 36 PT / 39 UIM` (571 ms)\* | `36 MC / 36 PT / 39 UIM` (569 ms)\* | **`24 MC / 36 PT / 39 UIM`** (253 ms) |
| **Total (8 designs)** | **`156` rep. (`152` phys.) MC / `461` PT / `269` UIM** | **2 failures** | **`118` MC (`-24.4%` rep. / `-22.4%` phys.) / `325` PT (`-29.5%`) / `217` UIM (`-19.3%`)** |

\*`fit1502.exe` reports 36 logical macrocells on `dense36_doubled` (packed into the 32 physical macrocells of `ATF1502AS`), whereas `atf15xx-fitter` co-packs all 12 buried flip-flops onto `PT2` of the 24 output macrocells via Logic Doubling.

### ATF1508AS (Multi-Block Datapaths & SoCs)

| Design | Package | `fit1508` (default) | `fit1508` (max-opt) | `atf15xx-fitter` (ours) |
| --- | --- | --- | --- | --- |
| `pwm4_spi_soc` (4-ch 8-bit PWM + SPI slave) | `PLCC84` | `88 MC / 346 PT / 223 UIM` (1326 ms) | `FAIL` (1378 ms) | **`80 MC (-9.1%) / 221 PT (-36.1%) / 137 UIM (-38.6%)`** (3677 ms) |
| `quad_cnt16_bus` (4× 16-bit timers + tri-state bus) | `TQFP100` | `FAIL` (671 ms) | `FAIL` (521 ms) | **`80 MC / 200 PT / 164 UIM`** (4060 ms) |
| `cnt64_ar_ce` (64-bit counter w/ AR & CE) | `PLCC84` | `FAIL` (874 ms) | `FAIL` (824 ms) | **`68 MC / 131 PT / 127 UIM`** (1361 ms) |
| `shift_alu48` (48-bit shift/counter + `\|q`) | `PQFP160` | `TIMEOUT (>15s)` | `FAIL` (820 ms) | **`54 MC / 196 PT / 121 UIM`** (2762 ms) |

### Speed Optimization Mode (`--optimize-speed` / `-O speed`)

Measured with [`tools/bench_vs_atmel.py`](tools/bench_vs_atmel.py) at the `-10` speed grade (Microchip Table 1-4 datasheet timing). In speed mode, `atf15xx-fitter` spends spare macrocells to flatten multi-level critical paths (`t_comb + t_uim + t_lad = 8.0 ns` per extra buried feedback hop) into single-level SOPs and replaces slower `5.0 ns` Foldback NANDs (`t_sexp`) with fast `0.8 ns` parallel cascade donors (`t_pexp`).

| Design | Device | `-O area` (default) | `-O speed` (`--optimize-speed`) | Delta |
| --- | --- | --- | --- | --- |
| `alu4_74181` (8-mode 4-bit ALU) | `ATF1502AS` | `22 MC / 2 FLB / 6 CAS`, `tPD = 56.6 ns` | **`24 MC / 0 FLB / 11 CAS`, `tPD = 36.4 ns`** | **`-20.2 ns (-35.7%)` tPD**, `+2 MC` |
| `foldback_mux_dec` (guarded 8-way decoder) | `ATF1502AS` | `2 MC / 1 FLB / 1 CAS`, `tPD = 15.8 ns` | **`2 MC / 0 FLB / 1 CAS`, `tPD = 10.8 ns`** | **`-5.0 ns (-31.6%)` tPD**, `+0 MC` |
| `pwm4_spi_soc` (4-ch 8-bit PWM + SPI slave) | `ATF1508AS` | `80 MC / 10 FLB / 8 CAS`, `Fmax = 31.4 MHz` | **`86 MC / 0 FLB / 14 CAS`, `Fmax = 36.2 MHz`** | **`+4.8 MHz (+15.3%)` Fmax**, `+6 MC` |
| `spi_master` (8-bit SPI + divider + FSM) | `ATF1502AS` | `17 MC / 0 FLB / 0 CAS`, `Fmax = 100.0 MHz` | `17 MC / 0 FLB / 0 CAS`, `Fmax = 100.0 MHz` | Already optimal |
| `uart_tx_8n1` (8N1 UART TX + prescaler) | `ATF1502AS` | `19 MC / 0 FLB / 0 CAS`, `tPD = 10.0 ns`, `Fmax = 100.0 MHz` | `19 MC / 0 FLB / 0 CAS`, `tPD = 10.0 ns`, `Fmax = 100.0 MHz` | Already optimal |
| `mc1_wide_dec` (11-PT decoder locked to `MC1`) | `ATF1502AS` | `3 MC / 0 FLB / 1 CAS`, `tPD = 18.8 ns` | `3 MC / 0 FLB / 1 CAS`, `tPD = 18.8 ns` | Already optimal |
| `quad_cnt16_bus` (4× 16-bit timers + tri-state bus) | `ATF1508AS` | `80 MC / 0 FLB / 4 CAS`, `tPD = 18.8 ns`, `Fmax = 53.2 MHz` | `80 MC / 0 FLB / 4 CAS`, `tPD = 18.8 ns`, `Fmax = 53.2 MHz` | Already optimal |
| `shift_alu48` (48-bit shift/counter + `\|q`) | `ATF1508AS` | `54 MC / 0 FLB / 0 CAS`, `tPD = 34.0 ns`, `Fmax = 29.4 MHz` | `54 MC / 0 FLB / 0 CAS`, `tPD = 34.0 ns`, `Fmax = 29.4 MHz` | Already optimal |

Why `atf15xx-fitter` wins on placement quality and fittability:
- **RTL sharing + 256-variable SOP minimization:** `yosys/synth_atf15xx.ys` preserves Yosys `$alu` resource sharing without requiring an external `abc` binary, while `src/opt` minimizes both polarities, synthesizes `D`/`~D`/`T`/`~T` registers, exploits hardware `PT2`-XOR, and runs CSE plus fixed-point `ΔMC <= 0` node collapsing.
- **40-wire UIM fan-in legalization:** Wide ripple-carry and comparator cones that exceed a single 16-MC Logic Block's 40-wire UIM limit (causing `fit1508.exe` to fail on `cnt64_ar_ce` or time out on `shift_alu48`) are automatically factored via order-independent wide-AND prefix reuse, wide-SOP partitioning, and pre-factor `D -> T` conversion.
- **Dual-resource packing, scarcity-aware neighbor `PT1` Foldback scavenging, speed mode & Simulated Annealing:** Combines Logic Doubling, `fb_mux = comb` pin/feedback sharing, self- and neighbor-`PT1` De Morgan Foldback NAND compression (automatically escalating to full scavenging with retry when macrocells or half-block boundaries are tight), an optional `-O speed` / `--optimize-speed` mode that spends spare macrocells to flatten critical paths into single-level SOPs with fast parallel cascades, and `MC1`-aware cascade overflow spilling with a bit-parallel 40-slot UIM bipartite matcher inside a 24,000-step multi-reheat Simulated Annealing placer.

## Architecture & Pipeline

```mermaid
flowchart LR
    V["Verilog + .pin"] --> YS["Yosys (synth_atf15xx.ys)"]
    YS --> FE["frontend (JSON / .tt2 / .pla)"]
    PLA[".tt2 / .pla + .pin"] --> FE
    FE --> OPT["opt (ESPRESSO, D/T, XOR, 40-UIM factoring)"]
    OPT --> PACK["pack (Logic Doubling, Foldback, Cascades)"]
    PACK --> PNR["pnr (SA Placer + 40-bit UIM Matcher)"]
    PNR --> STA["timing (STA -7/-10/-15/-20/-25)"]
    PNR --> VER["verify (.jed Decode + Equiv Check)"]
    VER --> OUT[".jed / .svf / .fit"]
    STA --> OUT
```

| Module | Responsibility |
| --- | --- |
| [`src/frontend/`](src/frontend/) | Yosys gate-level JSON parser (with multiplicative deep-chain splitting so ripple comparators do not explode exponentially), Berkeley PLA / WinCUPL `.tt2` parser, and `.pin` constraint loader. |
| [`src/ir/`](src/ir/) | Canonical `CpldIr` and 256-signal bit-parallel ternary cube algebra (`VarMask([u128; 2])`). |
| [`src/opt/`](src/opt/) | Bit-parallel ESPRESSO-style SOP minimizer (`EXPAND`, `IRREDUNDANT`, unate-recursive Shannon tautology/complementation), 4-way `D`/`~D`/`T`/`~T` register synthesis, `PT2`-XOR bi-decomposition, CSE, fixed-point `ΔMC <= 0` collapsing, dead `CombNode` ID reuse, wide `D -> T` pre-conversion, order-independent wide-AND prefix reuse, wide-SOP partitioning, polarity-aware half-block cascade cube-count capping, and `flatten_critical_paths_for_speed` for `-O speed`. |
| [`src/pack/`](src/pack/) | Dual-resource Logic Doubling (`IO.A = xt`, `FF.D = PT2`, `MC.FB = ffq`), `fb_mux = comb` output feedback sharing, shared Foldback NAND compression simulator (with speed-mode cascade-over-foldback promotion), scarcity-aware `plan_neighbor_foldbacks` planner, cascade chain sizing, and global clock/clear/OE eligibility tracking. |
| [`src/pnr/`](src/pnr/) | Foldback-aware locked-pin cascade overflow legalization, unbonded-first / JTAG-buried-first contiguous half-block bin packing, adaptive scarcity placement retry loop with per-block `PT1` donor supply/demand tracking, `<200 ns` 40-bit bitwise UIM bipartite matcher with Hall-violator conflict diagnostics, 24,000-step multi-reheat Simulated Annealing placer, exact topological `max_comb_levels` calculation, and `GCLK1..3`/`GCLR`/`GOE1..6` promotion. |
| [`src/timing/`](src/timing/) | Datasheet Static Timing Analysis (`tPD`, `tSU`, `tCO`, `tZX`, `tCLR`, estimated `Fmax`) for speed grades `-7`, `-10`, `-15`, `-20`, and `-25`, accounting for intermediate feedback routing hops, Foldback NANDs, cascades, and reduced-power `tRPA` adders. |
| [`src/verify/`](src/verify/) | Independent 32-row silicon macrocell truth-table `.jed` decoder and cycle-accurate equivalence verifier executed automatically on every compile (exhaustive up to 12 variables, deterministic PRNG coverage above). |
| [`src/bitstream/`](src/bitstream/) | JESD3-C `.jed` writer/parser (with fuse and transmission checksums), OpenOCD-ready JTAG `.svf` generator (safe row-512 JTAG-lock ordering and leading-zero hex padding), and `.fit` report formatter. |
| [`src/chipdb/`](src/chipdb/) | Embedded gzip-compressed fuse databases and default template `.jed` files for `ATF1502AS`, `ATF1504AS`, and `ATF1508AS`. |

## Quick Start

### Prebuilt Binaries

Download prebuilt release archives (each bundled with `yosys/synth_atf15xx.ys`, `README.md`, `LICENSE`, and `LICENSE.prjbureau`) from [GitHub Releases](https://github.com/close2/atf15xx-fitter/releases):

- **Linux:** `x86_64-unknown-linux-gnu`, static `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-gnu`, static `aarch64-unknown-linux-musl` (`.tar.gz`)
- **Windows:** `x86_64-pc-windows-msvc` (`.zip`)
- **macOS:** `aarch64-apple-darwin`, `x86_64-apple-darwin` (`.tar.gz`)

Verify downloads with the published `SHA256SUMS.txt`.

### Linux Distribution Packages & Package Managers

Linux `.deb`, `.rpm`, and `.apk` packages wrap the static `musl` binaries (`amd64`/`x86_64` and `arm64`/`aarch64`), so they work across older and newer distro releases without `glibc` version constraints.

- **Debian / Ubuntu / Raspberry Pi OS (`.deb`):**
  ```bash
  sudo apt install ./atf15xx-fitter_1.0.2_amd64.deb   # or _arm64.deb
  ```
- **Fedora / RHEL / Rocky / AlmaLinux / openSUSE (`.rpm`):**
  ```bash
  sudo dnf install --nogpgcheck https://github.com/close2/atf15xx-fitter/releases/download/v1.0.2/atf15xx-fitter-1.0.2-1.x86_64.rpm
  ```
- **Alpine Linux (`.apk`):**
  ```bash
  sudo apk add --allow-untrusted ./atf15xx-fitter_1.0.2_x86_64.apk   # or _aarch64.apk
  ```
- **Arch Linux ([AUR](https://aur.archlinux.org/packages/atf15xx-fitter-bin)):**
  ```bash
  paru -S atf15xx-fitter-bin   # or atf15xx-fitter (builds from source)
  ```
- **Cargo / `cargo-binstall` ([crates.io](https://crates.io/crates/atf15xx-fitter)):**
  ```bash
  cargo binstall atf15xx-fitter   # or: cargo install atf15xx-fitter --locked
  ```

### Build

```bash
cargo build --release
```

The only runtime dependencies are compiled into the static binary (`flate2`, `serde`, `serde_json`). For Verilog input, install `yosys` (no external `abc` binary is required).

### 1. Verilog + Yosys → JEDEC / SVF → OpenOCD

```bash
yosys -p "read_verilog design.v; script yosys/synth_atf15xx.ys; write_json design.json"
./target/release/atf15xx-fitter \
  -i design.json \
  -d ATF1508AS \
  -p PLCC84 \
  --pins design.pin \
  -o design.jed \
  --svf design.svf
openocd -f interface/ftdi/your-jtag.cfg -c "init; svf design.svf; shutdown"
```

### 2. WinCUPL / Berkeley PLA (`.tt2` / `.pla`) & Legacy `fit15xx.exe` Drop-In Mode

`atf15xx-fitter` accepts legacy `fit15xx.exe` flags for drop-in Makefile and WinCUPL compatibility:

```bash
./target/release/atf15xx-fitter \
  -i design.tt2 \
  -tech ATF1502AS \
  -device PLCC44 \
  -preassign keep \
  -strategy JTAG=on \
  -o design.jed
```

### Pin Constraint File (`.pin`) Format

```text
# signal = pin_number [OPEN_DRAIN] [SLOW|FAST] [MC=n]
clk = 43
rst = 1
irq_n = 19 OPEN_DRAIN
data[0] = 8
```

### CLI Options

| Flag | Description |
| --- | --- |
| `-i, --input <FILE>` | Input Yosys JSON (`.json`) or Berkeley PLA / WinCUPL (`.tt2`, `.pla`) |
| `-o, --output <FILE>` | Output JEDEC file (`.jed`) [default: `<input_stem>.jed`] |
| `--svf <FILE>` | Optional JTAG SVF output (`.svf`) |
| `--report <FILE>` | Optional fitter report output (`.fit`) [default: `<output_stem>.fit`] |
| `-d, --tech <DEVICE>` | Target device (`ATF1502AS`, `ATF1504AS`, `ATF1508AS`, `ASV`/`ASL`, or CUPL mnemonic) |
| `-p, --device, -dev <PKG>` | Package (`PLCC44`, `TQFP44`, `PLCC68`, `PLCC84`, `PQFP100`, `TQFP100`, `PQFP160`) |
| `--pins <FILE.pin>` | Optional `.pin` constraint file |
| `--top <MODULE>` | Top module name for multi-module Yosys JSON |
| `-ifmt, --format <FMT>` | Input format: `auto`, `json`, `tt2`, `pla` |
| `-preassign <MODE>` | Pin constraint handling: `keep` (default), `try`, `ignore` |
| `-tpd, --speed <GRADE>` | Speed grade in ns: `7`, `10`, `15`, `20`, `25` (defaults per variant: `AS=10`, `ASL=25`, `ASV=15`, `ASVL=20`) |
| `-O, --opt <area\|speed>` | Optimization goal: `area` (default) or `speed` (e.g. `alu4_74181`: `56.6 ns` → `36.4 ns` tPD on `-10`, spending 2 spare MCs) |
| `--optimize-speed` | Shorthand for `-O speed`: flatten critical paths into single-level SOP + parallel cascades |
| `--low-power <on\|off>` | Enable macrocell reduced-power mode (adds `tRPA`; default: `off`) |
| `--jtag <on\|off>` | Reserve JTAG ISP pins (default: `on`) |
| `--pin-keeper <on\|off>` | Enable bus-keeper termination (default: `off`) |
| `-str, -strategy <KEY=VAL>` | Legacy strategy options (`JTAG`, `pin_keep`, `mc_power`, `open_drain`, `output_fast`, `security`, `ues`, `pinfile`, …) |

## Repository Layout & Developer Tools

- [`data/`](data/) — Compressed chip databases (`atf1502as.json.gz`, `atf1504as.json.gz`, `atf1508as.json.gz`) and default template `.jed` files.
- [`yosys/synth_atf15xx.ys`](yosys/synth_atf15xx.ys) — Yosys synthesis script (`synth -flatten -noabc` + `dfflegalize` + `simplemap` + `opt_clean -purge`).
- [`tests/integration.rs`](tests/integration.rs) — End-to-end tests covering all three device families, Yosys JSON, `.tt2`/PLA, `PT2`-XOR, Foldback NAND, neighbor `PT1` Foldback scavenging on a 100%-full 32-MC chip, `-O speed` critical-path flattening into single-level parallel cascades, `MC1`-locked cascade overflow, Logic Doubling, 64-bit wide-cone DFF factoring, and SVF row-512 safety padding.
- [`tools/fuzz_1508.py`](tools/fuzz_1508.py) — Parallel clean-room `ATF1508AS` fuse-map fuzzer (generates `data/atf1508as.json.gz` and `data/atf1508as_template.jed`, verifying affine pair-linearity, `GOE1..6` split symmetry, 8-block canonical UIM mirror closure, and all 320 product-term crosspoint columns).
- [`tools/bench_vs_atmel.py`](tools/bench_vs_atmel.py) — Head-to-head QoR benchmark harness comparing `atf15xx-fitter` against Atmel `fit1502.exe` and `fit1508.exe` (requires locally supplied vendor binaries in gitignored `vendor/`).

Run the test suite with:

```bash
cargo test --release
```

## Acknowledgements & License

- `atf15xx-fitter` source code is licensed under the [Apache License, Version 2.0](LICENSE).
- The `ATF1502AS` and `ATF1504AS` fuse databases (`data/atf1502as.json.gz`, `data/atf1504as.json.gz`), template `.jed` files, JTAG ISC specifications, and clean-room fuzzer methodology derive from [Project Bureau (`prjbureau`)](https://github.com/whitequark/prjbureau) by Catherine (whitequark) and contributors ([0BSD](data/LICENSE.prjbureau)).
- The `ATF1508AS` fuse database (`data/atf1508as.json.gz`) and template `.jed` were cleanly generated by [`tools/fuzz_1508.py`](tools/fuzz_1508.py) using the same 0BSD methodology. No proprietary or GPL-licensed code or fuse tables are included in this repository.
