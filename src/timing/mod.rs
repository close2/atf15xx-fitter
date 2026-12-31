//! Datasheet Static Timing Analyzer (STA) for ATF1502AS(L) / ATF1504AS(L/V/VL) / ATF1508AS(L).
//!
//! Parameters match Table 1-4 ("AC Characteristics") of Microchip datasheets:
//! - DS20006619A (`ATF1502AS` / `ATF1502ASL`: -7, -10, -25)
//! - DS20006580A (`ATF1504AS` / `ATF1504ASL`: -7, -10, -25)
//! - DS20006682A (`ATF1508AS` / `ATF1508ASL`: -7, -10, -25)
//! - DS20006185A (`ATF1504ASV` / `ATF1504ASVL`: -15, -20)

use crate::DeviceFamily;
use crate::pnr::FitResult;

#[derive(Debug, Clone)]
pub struct SpeedParams {
    pub t_pd1: f64,
    pub t_su_gclk: f64,
    pub t_fsu_gclk: f64,
    pub t_asu: f64,
    pub t_cop: f64,
    pub t_acop: f64,
    pub f_cnt_mhz: f64,
    pub f_acnt_mhz: f64,
    pub t_ch_cl: f64,
    pub t_ach: f64,
    pub t_acl: f64,
    pub t_in: f64,
    pub t_uim: f64,
    pub t_lad: f64,
    pub t_lac: f64,
    pub t_ic: f64,
    pub t_en: f64,
    pub t_comb: f64,
    pub t_rd: f64,
    pub t_su_reg: f64,
    pub t_glob: f64,
    pub t_sexp: f64,
    pub t_pexp: f64,
    pub t_zx1: f64,
    pub t_zx3: f64,
    pub t_pre_clr: f64,
    pub t_slow_slew_add: f64,
    pub t_rpa: f64,
}

impl SpeedParams {
    pub fn for_device(family: DeviceFamily, speed_grade: u8) -> Self {
        match speed_grade {
            0..=8 => Self {
                // -7 (7.5 ns, 5V AS)
                t_pd1: 7.5,
                t_su_gclk: 6.0,
                t_fsu_gclk: 3.0,
                t_asu: 3.0,
                t_cop: 4.5,
                t_acop: 7.5,
                f_cnt_mhz: 125.0,
                f_acnt_mhz: 125.0,
                t_ch_cl: 6.0,
                t_ach: 3.0,
                t_acl: 3.0,
                t_in: 0.5,
                t_uim: 1.0,
                t_lad: 3.0,
                t_lac: 3.0,
                t_ic: 3.0,
                t_en: 3.0,
                t_comb: 1.0,
                t_rd: 1.0,
                t_su_reg: 3.0,
                t_glob: 1.0,
                t_sexp: 4.0,
                t_pexp: 0.8,
                t_zx1: 4.0,
                t_zx3: 9.0,
                t_pre_clr: 2.0,
                t_slow_slew_add: 3.0,
                t_rpa: 10.0,
            },
            9..=12 => Self {
                // -10 (10.0 ns, 5V AS)
                t_pd1: 10.0,
                t_su_gclk: 7.0,
                t_fsu_gclk: 3.0,
                t_asu: 3.0,
                t_cop: 5.0,
                t_acop: 10.0,
                f_cnt_mhz: 100.0,
                f_acnt_mhz: 100.0,
                t_ch_cl: 8.0,
                t_ach: 4.0,
                t_acl: 4.0,
                t_in: 0.5,
                t_uim: 1.0,
                t_lad: 5.0,
                t_lac: 5.0,
                t_ic: 5.0,
                t_en: 5.0,
                t_comb: 2.0,
                t_rd: 2.0,
                t_su_reg: 3.0,
                t_glob: 1.0,
                t_sexp: 5.0,
                t_pexp: 0.8,
                t_zx1: 5.0,
                t_zx3: 9.0,
                t_pre_clr: 3.0,
                t_slow_slew_add: if family == DeviceFamily::Atf1508As {
                    3.0
                } else {
                    4.0
                },
                t_rpa: 11.0,
            },
            13..=17 => Self {
                // -15 (15.0 ns, 3.3V ASV)
                t_pd1: 15.0,
                t_su_gclk: 11.0,
                t_fsu_gclk: 3.0,
                t_asu: 5.0,
                t_cop: 9.0,
                t_acop: 15.0,
                f_cnt_mhz: 76.9,
                f_acnt_mhz: 76.9,
                t_ch_cl: 10.0,
                t_ach: 6.0,
                t_acl: 6.0,
                t_in: 2.0,
                t_uim: 2.0,
                t_lad: 6.0,
                t_lac: 3.5,
                t_ic: 6.0,
                t_en: 6.0,
                t_comb: 2.0,
                t_rd: 2.0,
                t_su_reg: 5.0,
                t_glob: 2.0,
                t_sexp: 8.0,
                t_pexp: 1.0,
                t_zx1: 7.0,
                t_zx3: 10.0,
                t_pre_clr: 4.0,
                t_slow_slew_add: 2.0,
                t_rpa: 10.0,
            },
            18..=22 => Self {
                // -20 (20.0 ns, 3.3V ASVL)
                t_pd1: 20.0,
                t_su_gclk: 13.5,
                t_fsu_gclk: 3.0,
                t_asu: 7.0,
                t_cop: 12.0,
                t_acop: 18.5,
                f_cnt_mhz: 66.0,
                f_acnt_mhz: 58.8,
                t_ch_cl: 12.0,
                t_ach: 8.0,
                t_acl: 8.0,
                t_in: 2.5,
                t_uim: 2.5,
                t_lad: 8.0,
                t_lac: 4.5,
                t_ic: 7.0,
                t_en: 7.0,
                t_comb: 3.0,
                t_rd: 2.5,
                t_su_reg: 6.0,
                t_glob: 3.0,
                t_sexp: 10.0,
                t_pexp: 1.0,
                t_zx1: 9.0,
                t_zx3: 11.0,
                t_pre_clr: 5.0,
                t_slow_slew_add: 2.0,
                t_rpa: 13.0,
            },
            23..=u8::MAX => Self {
                // -25 (25.0 ns, 5V ASL)
                t_pd1: 25.0,
                t_su_gclk: 20.0,
                t_fsu_gclk: if family == DeviceFamily::Atf1508As {
                    3.0
                } else {
                    5.0
                },
                t_asu: 5.0,
                t_cop: 13.0,
                t_acop: 25.0,
                f_cnt_mhz: 50.0,
                f_acnt_mhz: 50.0,
                t_ch_cl: 14.0,
                t_ach: 10.0,
                t_acl: 10.0,
                t_in: 2.0,
                t_uim: 2.0,
                t_lad: 8.0,
                t_lac: 8.0,
                t_ic: 8.0,
                t_en: 8.0,
                t_comb: 2.0,
                t_rd: 2.0,
                t_su_reg: 6.0,
                t_glob: 1.0,
                t_sexp: 12.0,
                t_pexp: if family == DeviceFamily::Atf1502As {
                    2.0
                } else {
                    1.2
                },
                t_zx1: 10.0,
                t_zx3: 12.0,
                t_pre_clr: 6.0,
                t_slow_slew_add: if family == DeviceFamily::Atf1508As {
                    6.0
                } else {
                    4.0
                },
                t_rpa: 15.0,
            },
        }
    }
}

#[derive(Debug, Clone)]
pub struct TimingReport {
    pub speed_grade: u8,
    pub low_power: bool,
    pub max_tpd_ns: f64,
    pub max_tsu_ns: f64,
    pub max_tco_ns: f64,
    pub max_tzx_ns: Option<f64>,
    pub max_tclr_ns: Option<f64>,
    pub est_fmax_mhz: Option<f64>,
}

pub fn analyze_timing(
    family: DeviceFamily,
    speed_grade: u8,
    low_power: bool,
    fit: &FitResult,
) -> TimingReport {
    let p = SpeedParams::for_device(family, speed_grade);
    // Table 1-4 Note 1: tRPA must be added to tLAD, tLAC, tIC, tACL/tACH, tEN, and tSEXP
    // for macrocells running in reduced-power mode.
    let lp = if low_power { p.t_rpa } else { 0.0 };

    let extra_hops = (fit.max_comb_levels.max(1) - 1) as f64;
    let hop_delay = p.t_comb + p.t_uim + p.t_lad + lp;
    let cas_delay = fit.max_cascade_hops as f64 * p.t_pexp;
    let flb_delay = if fit.used_foldbacks > 0 {
        p.t_sexp + lp
    } else {
        0.0
    };
    let slew_add = if fit.any_slow_slew_output {
        p.t_slow_slew_add
    } else {
        0.0
    };

    let max_tpd_ns = if fit.has_comb_paths {
        (p.t_pd1 + lp) + extra_hops * hop_delay + cas_delay + flb_delay + slew_add
    } else {
        0.0
    };

    let max_tzx_ns = if fit.uses_pterm_oe {
        let t_zx_buf = if fit.any_slow_slew_output {
            p.t_zx3
        } else {
            p.t_zx1
        };
        Some(p.t_in + p.t_uim + p.t_lac + lp + t_zx_buf)
    } else {
        None
    };

    let max_tclr_ns = if fit.uses_pterm_async {
        Some(p.t_in + p.t_uim + p.t_lac + lp + p.t_pre_clr)
    } else {
        None
    };

    let (max_tsu_ns, max_tco_ns, est_fmax_mhz) = if !fit.register_mcs.is_empty() {
        let mut tsu = 0.0f64;
        if fit.uses_global_clock || !fit.uses_array_clock {
            let data_tsu = if fit.has_array_reg_data {
                (p.t_su_gclk + lp) + extra_hops * hop_delay + cas_delay + flb_delay
            } else {
                p.t_fsu_gclk
            };
            let ce_tsu = if fit.uses_pterm_ce {
                p.t_su_gclk - (p.t_lad - p.t_en) + lp
            } else {
                0.0
            };
            tsu = tsu.max(data_tsu.max(ce_tsu));
        }
        if fit.uses_array_clock {
            // Array clock adds tRPA to both the 1st-level tLAD and tIC paths.
            let tsu_aclk = p.t_asu + extra_hops * hop_delay + cas_delay + flb_delay;
            tsu = tsu.max(tsu_aclk);
        }

        let tco = if fit.uses_array_clock {
            p.t_acop + lp + slew_add
        } else {
            p.t_cop + slew_add
        };

        let base_cnt_ns = if fit.uses_array_clock {
            1000.0 / p.f_acnt_mhz
        } else {
            1000.0 / p.f_cnt_mhz
        };
        let period_datapath = (base_cnt_ns + lp) + extra_hops * hop_delay + cas_delay + flb_delay;
        let min_pulse_period = if fit.uses_array_clock {
            (p.t_ach + lp) + (p.t_acl + lp)
        } else {
            p.t_ch_cl
        };
        let fmax = 1000.0 / period_datapath.max(min_pulse_period);
        (tsu, tco, Some(fmax))
    } else {
        (0.0, 0.0, None)
    };

    TimingReport {
        speed_grade,
        low_power,
        max_tpd_ns,
        max_tsu_ns,
        max_tco_ns,
        max_tzx_ns,
        max_tclr_ns,
        est_fmax_mhz,
    }
}
