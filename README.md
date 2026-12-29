# atf15xx-fitter

Open-source place-and-route fitter for Microchip (formerly Atmel) **ATF15xx** CPLDs (`ATF1502AS`, `ATF1504AS`, `ATF1508AS`, including `ASV` and `ASL` variants).

## Planned Scope

- **Target Devices:** `ATF1502AS/ASV/ASL` (32 macrocells), `ATF1504AS/ASV/ASL` (64 macrocells), `ATF1508AS/ASV/ASL` (128 macrocells)
- **Input Formats:**
  - Yosys JSON netlist
  - Berkeley PLA / `.tt2` (compatible with legacy CUPL / `fit15xx` flows)
- **Output Formats:**
  - JEDEC (`.jed`) fuse maps
  - JTAG SVF (`.svf`) programming vectors

## Acknowledgements

Device architecture and fuse map documentation builds upon [Project Bureau (`prjbureau`)](https://github.com/whitequark/prjbureau) (0BSD).

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
