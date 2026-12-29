//! Datasheet Static Timing Analyzer (STA) for ATF1502AS / ATF1504AS / ATF1508AS.

use crate::DeviceFamily;
use crate::pnr::FitResult;

#[derive(Debug, Clone)]
pub struct SpeedParams {
    pub t_in: f64,
    pub t_fin: f64,
    pub t_lad: f64,
    pub t_sexp: f64,
    pub t_pexp: f64,
    pub t_glob: f64,
    pub t_ic: f64,
    pub t_rd: f64,
    pub t_su_int: f64,
    pub t_od_fast: f64,
    pub t_od_slow: f64,
    pub t_lp_penalty: f64,
}

impl SpeedParams {
    pub fn for_device(_family: DeviceFamily, speed_grade: u8) -> Self {
        // Additive timing parameters from Microchip ATF1502AS / ATF1504AS / ATF1508AS datasheets
        match speed_grade {
            0..=8 => Self {
                // -7 (7.5 ns)
                t_in: 1.5,
                t_fin: 1.0,
                t_lad: 4.0,
                t_sexp: 2.5,
                t_pexp: 0.8,
                t_glob: 1.0,
                t_ic: 4.0,
                t_rd: 1.0,
                t_su_int: 1.5,
                t_od_fast: 2.0,
                t_od_slow: 4.5,
                t_lp_penalty: 5.0,
            },
            9..=12 => Self {
                // -10 (10.0 ns)
                t_in: 2.0,
                t_fin: 1.5,
                t_lad: 5.5,
                t_sexp: 3.5,
                t_pexp: 1.0,
                t_glob: 1.5,
                t_ic: 5.5,
                t_rd: 1.3,
                t_su_int: 2.0,
                t_od_fast: 2.5,
                t_od_slow: 5.5,
                t_lp_penalty: 7.0,
            },
            _ => Self {
                // -15 (15.0 ns) and slower
                t_in: 3.0,
                t_fin: 2.0,
                t_lad: 8.5,
                t_sexp: 5.0,
                t_pexp: 1.5,
                t_glob: 2.2,
                t_ic: 8.5,
                t_rd: 2.0,
                t_su_int: 3.0,
                t_od_fast: 3.5,
                t_od_slow: 7.5,
                t_lp_penalty: 10.0,
            },
        }
    }
}

#[derive(Debug, Clone)]
pub struct TimingReport {
    pub speed_grade: u8,
    pub max_tpd_ns: f64,
    pub max_tsu_ns: f64,
    pub max_tco_ns: f64,
    pub est_fmax_mhz: Option<f64>,
}

pub fn analyze_timing(
    family: DeviceFamily,
    speed_grade: u8,
    low_power: bool,
    fit: &FitResult,
) -> TimingReport {
    let p = SpeedParams::for_device(family, speed_grade);
    let lp = if low_power { p.t_lp_penalty } else { 0.0 };

    let max_cascade = fit.max_cascade_hops as f64;
    let max_levels = (fit.max_comb_levels.max(1)) as f64;
    let od = if fit.any_slow_slew_output {
        p.t_od_slow
    } else {
        p.t_od_fast
    };

    let max_tpd_ns = if fit.has_comb_paths {
        p.t_in
            + max_levels * (p.t_lad + lp)
            + (max_levels - 1.0).max(0.0) * p.t_rd
            + max_cascade * p.t_pexp
            + usize::from(fit.used_foldbacks > 0) as f64 * p.t_sexp
            + od
    } else {
        0.0
    };

    let (max_tsu_ns, max_tco_ns, est_fmax_mhz) = if !fit.register_mcs.is_empty() {
        let min_clk_delay = if fit.uses_global_clock || !fit.uses_array_clock {
            p.t_glob
        } else {
            p.t_in + p.t_ic
        };
        let max_clk_delay = if fit.uses_array_clock {
            p.t_in + p.t_ic
        } else {
            p.t_glob
        };
        let extra_hops = (max_levels - 1.0).max(0.0);
        let flb_delay = usize::from(fit.used_foldbacks > 0) as f64 * p.t_sexp;
        let data_delay = p.t_in
            + max_levels * (p.t_lad + lp)
            + extra_hops * p.t_rd
            + max_cascade * p.t_pexp
            + flb_delay;
        let tsu = (data_delay + p.t_su_int - min_clk_delay).max(p.t_fin + p.t_su_int);
        let tco = max_clk_delay + p.t_rd + od;
        let internal_period = p.t_rd
            + max_levels * (p.t_lad + lp)
            + extra_hops * p.t_rd
            + max_cascade * p.t_pexp
            + flb_delay
            + p.t_su_int;
        let fmax = 1000.0 / internal_period;
        (tsu, tco, Some(fmax))
    } else {
        (0.0, 0.0, None)
    };

    TimingReport {
        speed_grade,
        max_tpd_ns,
        max_tsu_ns,
        max_tco_ns,
        est_fmax_mhz,
    }
}
