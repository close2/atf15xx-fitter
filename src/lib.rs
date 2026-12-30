//! Open-source place-and-route fitter for Microchip/Atmel ATF15xx CPLDs.

pub mod bitstream;
pub mod chipdb;
pub mod frontend;
pub mod ir;
pub mod opt;
pub mod pack;
pub mod pnr;
pub mod timing;
pub mod verify;

use crate::bitstream::jedec::JedecFile;
use crate::bitstream::report::format_fit_report;
use crate::bitstream::svf::generate_svf;
use crate::chipdb::ChipDb;
use crate::ir::{CpldIr, FitterOptions};
use crate::opt::optimize_ir_with_init;
use crate::pnr::{FitResult, fit_design};
use crate::timing::{TimingReport, analyze_timing};

/// Supported ATF15xx AS-series device densities.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceFamily {
    Atf1502As,
    Atf1504As,
    Atf1508As,
}

impl DeviceFamily {
    pub const fn macrocell_count(self) -> usize {
        match self {
            Self::Atf1502As => 32,
            Self::Atf1504As => 64,
            Self::Atf1508As => 128,
        }
    }

    pub const fn logic_block_count(self) -> usize {
        self.macrocell_count() / 16
    }

    pub const fn canonical_name(self) -> &'static str {
        match self {
            Self::Atf1502As => "ATF1502AS",
            Self::Atf1504As => "ATF1504AS",
            Self::Atf1508As => "ATF1508AS",
        }
    }

    /// Parse device family from modern names (`ATF1502AS`, `1504ASV`) or legacy CUPL/fitter
    /// mnemonics (`p1502c44`, `f1504tqfp44`, `1508`).
    pub fn parse_name(s: &str) -> Option<Self> {
        let up = s.trim().to_ascii_uppercase();
        if up.contains("1502") {
            Some(Self::Atf1502As)
        } else if up.contains("1504") {
            Some(Self::Atf1504As)
        } else if up.contains("1508") {
            Some(Self::Atf1508As)
        } else {
            None
        }
    }
}

#[derive(Debug, Clone)]
pub struct CompiledArtifacts {
    pub jed_text: String,
    pub svf_text: String,
    pub fit_report: String,
    pub fit: FitResult,
    pub timing: TimingReport,
}

/// Run the full optimization, packing, placement, UIM routing, STA, verification, and
/// `.jed` / `.svf` / `.fit` generation pipeline on `ir`.
pub fn compile_design(
    family: DeviceFamily,
    package: &str,
    mut ir: CpldIr,
    options: &FitterOptions,
) -> Result<CompiledArtifacts, String> {
    let db = ChipDb::get(family)?;
    let resolved_pkg = db
        .resolve_package_name(package)
        .ok_or_else(|| format!("unsupported package '{package}' for {}", family.canonical_name()))?
        .to_string();

    let mut pre_opt_ir = ir.clone();
    if options.open_drain_default {
        for out in &mut pre_opt_ir.outputs {
            out.open_drain = true;
        }
    }
    for out in &mut pre_opt_ir.outputs {
        out.fast_slew = pre_opt_ir
            .fast_slew_overrides
            .get(&out.name)
            .copied()
            .unwrap_or(out.fast_slew && options.fast_slew_default);
    }

    optimize_ir_with_init(&mut ir, options.power_up_reset)?;
    let fit = if options.optimize_speed {
        let area_baseline_ir = ir.clone();
        let locked_caps =
            crate::pnr::compute_locked_output_cube_caps(db, &resolved_pkg, &ir, options);
        let mut chosen = None;
        for pct in [100usize, 80, 0] {
            let mut cand_ir = area_baseline_ir.clone();
            if pct > 0 {
                let target_mcs = (db.macrocells.len() * pct) / 100;
                if crate::opt::flatten_critical_paths_for_speed_with_init(
                    &mut cand_ir,
                    target_mcs,
                    &locked_caps,
                    options.power_up_reset,
                )
                .is_err()
                {
                    continue;
                }
            }
            if let Ok(res) = fit_design(db, &resolved_pkg, &mut cand_ir, options) {
                ir = cand_ir;
                chosen = Some(res);
                break;
            }
        }
        match chosen {
            Some(res) => res,
            None => {
                let mut fallback_opts = options.clone();
                fallback_opts.optimize_speed = false;
                ir = area_baseline_ir;
                fit_design(db, &resolved_pkg, &mut ir, &fallback_opts)?
            }
        }
    } else {
        fit_design(db, &resolved_pkg, &mut ir, options)?
    };
    // Verify the final bitstream directly against the untouched pre-optimization IR!
    crate::verify::equiv::verify_fitted_bitstream(db, &pre_opt_ir, &fit, &fit.fuses, options)?;
    let timing = analyze_timing(family, options.speed_grade, options.low_power, &fit);

    let header = format!(
        "JEDEC file for: {} {}\nCreated by: atf15xx-fitter {}\nDesign: {}",
        family.canonical_name(),
        resolved_pkg,
        env!("CARGO_PKG_VERSION"),
        ir.design_name
    );
    let jed = JedecFile::new(header.clone(), fit.fuses.clone());
    let jed_text = jed.to_jed_string();
    let svf_text = generate_svf(family, &fit.fuses, &header)?;
    let fit_report = format_fit_report(&ir.design_name, db, &resolved_pkg, &fit, &timing);

    Ok(CompiledArtifacts {
        jed_text,
        svf_text,
        fit_report,
        fit,
        timing,
    })
}

#[cfg(test)]
mod tests {
    use super::DeviceFamily;

    #[test]
    fn device_counts() {
        assert_eq!(DeviceFamily::Atf1502As.macrocell_count(), 32);
        assert_eq!(DeviceFamily::Atf1504As.macrocell_count(), 64);
        assert_eq!(DeviceFamily::Atf1508As.macrocell_count(), 128);
        assert_eq!(DeviceFamily::Atf1508As.logic_block_count(), 8);
    }
}
