//! `smelt build --timings [FILE]` — a self-contained HTML timing report.
//!
//! Cargo's `--timings` writes an interactive page; this is the smelt
//! counterpart: one HTML file with no external requests and no scripts,
//! rendering the total wall, one bar per unit (its observed wall and
//! whether it was reused or rebuilt), and one bar per phase row. Every
//! string that reaches the page is escaped — crate names and paths come
//! from manifests and are untrusted input.

use std::fmt::Write as _;
use std::path::Path;

use smelt_driver::BuildReport;

use crate::cli::DEFAULT_TIMINGS_FILE;

/// Render the timing report for `report`, rooted at `root`.
#[must_use]
pub fn render(root: &Path, report: &BuildReport) -> String {
    let total = total_wall_us(report);
    let units = unit_walls(report);
    let max_us = units
        .iter()
        .copied()
        .chain(report.phases.iter().map(|phase| phase.us))
        .chain(std::iter::once(total))
        .max()
        .unwrap_or(0);

    let mut html = String::new();
    let _ = writeln!(html, "<!DOCTYPE html>");
    let _ = writeln!(html, "<html lang=\"en\">");
    let _ = writeln!(html, "<head>");
    let _ = writeln!(html, "<meta charset=\"utf-8\">");
    let _ = writeln!(html, "<title>smelt build timings</title>");
    let _ = writeln!(
        html,
        "<style>\
body{{font-family:system-ui,sans-serif;margin:2rem;color:#1c1e21;background:#fafafa}}\
h1{{font-size:1.4rem}}h2{{font-size:1.1rem;margin-top:2rem}}\
.root,.total{{color:#555;margin:.3rem 0}}\
table{{border-collapse:collapse;width:100%;max-width:64rem}}\
th,td{{padding:.35rem .5rem;border-bottom:1px solid #ddd;text-align:left;vertical-align:middle}}\
th{{font-weight:600;color:#444}}\
td.bar{{width:45%}}\
.bar-track{{background:#e6e6e6;border-radius:3px;height:1rem;overflow:hidden}}\
.bar-fill{{height:100%;background:#3b82f6}}\
.rebuilt .bar-fill{{background:#f97316}}\
.time{{white-space:nowrap;font-variant-numeric:tabular-nums}}\
.state{{white-space:nowrap}}\
.empty{{color:#777;font-style:italic}}\
</style>"
    );
    let _ = writeln!(html, "</head>");
    let _ = writeln!(html, "<body>");
    let _ = writeln!(html, "<main>");
    let _ = writeln!(html, "<h1>smelt build timings</h1>");
    let _ = writeln!(
        html,
        "<p class=\"root\">root: {}</p>",
        escape_html(&root.display().to_string())
    );
    let _ = writeln!(
        html,
        "<p class=\"total\">total wall: <strong>{}</strong></p>",
        format_duration(total)
    );
    render_units(&mut html, report, &units, max_us);
    render_phases(&mut html, report, max_us);
    let _ = writeln!(html, "</main>");
    let _ = writeln!(html, "</body>");
    let _ = writeln!(html, "</html>");
    html
}

/// Render the per-unit section: one row per unit, with its observed wall
/// and whether it was reused or rebuilt.
fn render_units(html: &mut String, report: &BuildReport, units: &[u64], max_us: u64) {
    let _ = writeln!(html, "<section id=\"units\">");
    let _ = writeln!(html, "<h2>Units</h2>");
    if report.units.is_empty() {
        let _ = writeln!(html, "<p class=\"empty\">no units</p>");
    } else {
        let _ = writeln!(
            html,
            "<table><thead><tr><th>unit</th><th>state</th><th>wall</th><th>bar</th></tr></thead><tbody>"
        );
        for (unit, wall) in report.units.iter().zip(units.iter().copied()) {
            let state = if unit.rebuilt { "rebuilt" } else { "reused" };
            let _ = writeln!(
                html,
                "<tr class=\"{state}\"><td>{package} / {name}</td><td class=\"state\">{state}</td>\
<td class=\"time\">{wall}</td><td class=\"bar\"><div class=\"bar-track\">\
<div class=\"bar-fill\" style=\"width:{pct}%\"></div></div></td></tr>",
                package = escape_html(&unit.package),
                name = escape_html(&unit.name),
                wall = format_duration(wall),
                pct = percent(wall, max_us),
            );
        }
        let _ = writeln!(html, "</tbody></table>");
    }
    let _ = writeln!(html, "</section>");
}

/// Render the per-phase section: one row per phase row the build report
/// carries, including the honest zero-count rows.
fn render_phases(html: &mut String, report: &BuildReport, max_us: u64) {
    let _ = writeln!(html, "<section id=\"phases\">");
    let _ = writeln!(html, "<h2>Phases</h2>");
    if report.phases.is_empty() {
        let _ = writeln!(html, "<p class=\"empty\">no phase rows</p>");
    } else {
        let _ = writeln!(
            html,
            "<table><thead><tr><th>phase</th><th>count</th><th>bytes</th><th>wall</th><th>bar</th></tr></thead><tbody>"
        );
        for phase in &report.phases {
            let _ = writeln!(
                html,
                "<tr><td>{name}</td><td class=\"time\">{count}</td><td class=\"time\">{bytes}</td>\
<td class=\"time\">{wall}</td><td class=\"bar\"><div class=\"bar-track\">\
<div class=\"bar-fill\" style=\"width:{pct}%\"></div></div></td></tr>",
                name = escape_html(phase.phase),
                count = phase.count,
                bytes = phase.bytes,
                wall = format_duration(phase.us),
                pct = percent(phase.us, max_us),
            );
        }
        let _ = writeln!(html, "</tbody></table>");
    }
    let _ = writeln!(html, "</section>");
}

/// Write the timing report to `path` (creating its parent directory when
/// needed). Returns the driver's I/O error shape on failure.
///
/// # Errors
///
/// Returns an error message naming the path when it cannot be written.
pub fn write(root: &Path, report: &BuildReport, path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("{}: {error}", parent.display()))?;
    }
    std::fs::write(path, render(root, report))
        .map_err(|error| format!("{}: {error}", path.display()))
}

/// The default file name `--timings` writes when no FILE follows it.
#[must_use]
pub fn default_file() -> &'static str {
    DEFAULT_TIMINGS_FILE
}

/// The build's total observed wall in microseconds: the latest scheduler
/// commit from the build's start. A build with no trace rows reports 0.
#[must_use]
pub fn total_wall_us(report: &BuildReport) -> u64 {
    report
        .trace
        .runs
        .iter()
        .map(|run| run.commit_us)
        .max()
        .unwrap_or(0)
}

/// One observed wall per unit, indexed like `report.units`: the span from
/// the unit's first run start to its last commit, zero when no trace row
/// names the unit (the honest absence).
fn unit_walls(report: &BuildReport) -> Vec<u64> {
    report
        .units
        .iter()
        .enumerate()
        .map(|(index, _)| {
            let runs = report
                .trace
                .runs
                .iter()
                .filter(|run| run.graph_index == index || run.unit == index);
            let start = runs.clone().map(|run| run.start_us).min();
            let end = runs.map(|run| run.commit_us).max();
            match (start, end) {
                (Some(start), Some(end)) => end.saturating_sub(start),
                _ => 0,
            }
        })
        .collect()
}

fn percent(value: u64, max: u64) -> u64 {
    if max == 0 {
        0
    } else {
        u64::try_from(u128::from(value) * 100 / u128::from(max)).unwrap_or(u64::MAX)
    }
}

/// Format microseconds for display: µs below 1 ms, ms below 1 s, seconds
/// above.
fn format_duration(us: u64) -> String {
    if us < 1_000 {
        format!("{us} us")
    } else if us < 1_000_000 {
        format!("{}.{:02} ms", us / 1_000, (us % 1_000) / 10)
    } else {
        format!("{}.{:02} s", us / 1_000_000, (us % 1_000_000) / 10_000)
    }
}

/// Escape every HTML metacharacter in an untrusted string.
#[must_use]
pub fn escape_html(input: &str) -> String {
    let mut escaped = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            other => escaped.push(other),
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::escape_html;

    #[test]
    fn html_metacharacters_are_escaped() {
        assert_eq!(
            escape_html("<script>alert(\"x&y\")</script>"),
            "&lt;script&gt;alert(&quot;x&amp;y&quot;)&lt;/script&gt;"
        );
        assert_eq!(escape_html("a'b"), "a&#39;b");
    }
}
