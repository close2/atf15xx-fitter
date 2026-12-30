//! Fitter summary report formatter (.fit).

use std::fmt::Write;

use crate::chipdb::ChipDb;
use crate::pnr::FitResult;
use crate::timing::TimingReport;

pub fn format_fit_report(
    design_name: &str,
    device_name: &str,
    db: &ChipDb,
    package: &str,
    fit: &FitResult,
    timing: &TimingReport,
) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "atf15xx-fitter Report for {design_name}");
    let _ = writeln!(
        out,
        "Device: {}  Package: {}  Macrocells: {}/{}",
        device_name,
        package,
        fit.used_macrocells,
        db.macrocells.len()
    );
    let _ = writeln!(
        out,
        "Active Product Terms: {} / {}",
        fit.used_product_terms,
        db.macrocells.len() * 5
    );
    let _ = writeln!(out, "\nBlock Utilization:");
    let _ = writeln!(
        out,
        "  Block  Macrocells  UIM Fan-In  Foldbacks  Cascades"
    );
    for b in &fit.block_stats {
        let _ = writeln!(
            out,
            "  {:5}  {:>2}/16       {:>2}/40       {:>2}/16      {:>2}",
            b.block_name, b.used_mcs, b.used_uim, b.used_foldbacks, b.used_cascades
        );
    }
    let _ = writeln!(out, "\nPin & Macrocell Assignments:");
    for line in &fit.pin_summary {
        let _ = writeln!(out, "  {line}");
    }
    if timing.low_power {
        let _ = writeln!(
            out,
            "\nStatic Timing Summary (speed grade -{}, reduced-power mode):",
            timing.speed_grade
        );
    } else {
        let _ = writeln!(
            out,
            "\nStatic Timing Summary (speed grade -{}):",
            timing.speed_grade
        );
    }
    let _ = writeln!(out, "  Worst Combinational tPD: {:.1} ns", timing.max_tpd_ns);
    let _ = writeln!(out, "  Worst Setup Time tSU:    {:.1} ns", timing.max_tsu_ns);
    let _ = writeln!(out, "  Worst Clock-to-Out tCO:  {:.1} ns", timing.max_tco_ns);
    if let Some(tzx) = timing.max_tzx_ns {
        let _ = writeln!(out, "  Worst Output Enable tZX: {:.1} ns", tzx);
    }
    if let Some(tclr) = timing.max_tclr_ns {
        let _ = writeln!(out, "  Async Clear/Preset tCLR: {:.1} ns", tclr);
    }
    if let Some(fmax) = timing.est_fmax_mhz {
        let _ = writeln!(out, "  Estimated Max Clock:     {:.1} MHz", fmax);
    }
    out
}
