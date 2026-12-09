//! The local HTML report: one standalone page, tables and inline SVG bar charts, no network.

use crate::driver::{MixedPhase, RunResult};
use crate::stats::median;
use std::collections::BTreeMap;
use std::fmt::Write;

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

struct Row<'a> {
    target: &'a str,
    runs: Vec<&'a RunResult>,
}

fn good(r: &RunResult) -> bool {
    r.verify_pass && r.error.is_none()
}

/// Why a run failed, in one short line.
fn reason(r: &RunResult) -> String {
    let text = match &r.error {
        Some(e) => e.lines().next().unwrap_or("").to_string(),
        None => r.verify.iter().find(|c| !c.pass).map(|c| format!("{}: {}", c.name, c.detail)).unwrap_or_default(),
    };
    text.chars().take(160).collect()
}

impl Row<'_> {
    /// The median over the runs that passed verification; a failed run's numbers do not count.
    fn med(&self, get: impl Fn(&RunResult) -> Option<f64>) -> Option<f64> {
        median(&self.runs.iter().filter(|r| good(r)).filter_map(|r| get(r)).collect::<Vec<_>>())
    }

    fn notes(&self) -> Vec<String> {
        let mut v: Vec<String> = self.runs.iter().flat_map(|r| r.notes.iter().cloned()).collect();
        v.sort();
        v.dedup();
        v
    }

    fn failure(&self) -> Option<String> {
        self.runs.iter().find(|r| !good(r)).map(|r| reason(r))
    }

    /// Planned repeats without a result: the matrix was interrupted, or the run never started.
    fn missing(&self) -> usize {
        let planned = self.runs.iter().map(|r| r.repeats_planned).max().unwrap_or(0);
        (1..=planned).filter(|n| !self.runs.iter().any(|r| r.repeat == *n)).count()
    }

    /// Repeats that passed verification, and repeats planned (the repeats run when no plan is recorded).
    fn reps(&self) -> (usize, usize) {
        (self.runs.iter().filter(|r| good(r)).count(), self.runs.len() + self.missing())
    }

    /// An app counts as passed only when every planned repeat ran and passed: a flaky or unfinished pass is no pass.
    fn passed(&self) -> bool {
        let (pass, planned) = self.reps();
        planned > 0 && pass == planned
    }

    fn unfinished(&self) -> Option<String> {
        let (missing, planned) = (self.missing(), self.reps().1);
        (missing > 0).then(|| format!("{missing} of {planned} planned repeats not run"))
    }

    /// Why the app does not count as passed: failed repeats first, then missing ones.
    fn why_not_passed(&self) -> String {
        self.failure().into_iter().chain(self.unfinished()).collect::<Vec<_>>().join("; ")
    }

    /// CSS class of the passed/planned mark: red for a failed repeat, amber when repeats are only missing.
    fn reps_class(&self) -> &'static str {
        if self.passed() { "ok" } else if self.failure().is_some() { "bad" } else { "part" }
    }

    /// Median read p95 of the mixed phase, only when the target passed the app.
    fn load_p95(&self) -> Option<f64> {
        self.med(|x| x.mixed.as_ref().filter(|m| m.reads > 0).map(|m| m.read_latency.p95_ms)).filter(|v| self.passed() && *v > 0.0)
    }
}

fn geo_mean(vs: &[f64]) -> Option<f64> {
    (!vs.is_empty()).then(|| (vs.iter().map(|v| v.ln()).sum::<f64>() / vs.len() as f64).exp())
}

/// The apps every ranked target has a value for: the one set all targets are compared over.
fn common_apps<'a>(apps: &[&'a str], ranked: &[&BTreeMap<&'a str, f64>]) -> Vec<&'a str> {
    apps.iter().copied().filter(|a| !ranked.is_empty() && ranked.iter().all(|m| m.contains_key(a))).collect()
}

/// One sortable number for the overview: apps passed first, the score (at most 100) only among equals.
fn rank_key(apps_passed: usize, score: Option<f64>) -> f64 {
    apps_passed as f64 * 1000.0 + score.unwrap_or(0.0).clamp(0.0, 999.0)
}

/// Phases compared in the summary: (name, unit, higher is better, getter).
type Getter = fn(&RunResult) -> Option<f64>;
const PHASES: &[(&str, &str, bool, Getter)] = &[
    ("boot", "s", false, |x| Some(x.boot_s)),
    ("write throughput", "cmd/s", true, |x| Some(x.write.per_s)),
    ("write p95", "ms", false, |x| Some(x.write.latency.p95_ms)),
    ("backlog drain", "s", false, |x| x.drain.as_ref().and_then(|d| d.drain_s)),
    ("projection rate", "writes/s", true, |x| x.drain.as_ref().and_then(|d| d.projection_per_s)),
    ("freshness p95", "ms", false, |x| x.mixed.as_ref().filter(|m| m.freshness.observed > 0 && x.drain.is_some()).map(|m| m.freshness.lag.p95_ms)),
    ("catch-up", "s", false, |x| x.catchup_s),
    ("timer lag p95", "ms", false, |x| x.timers.as_ref().filter(|t| t.observed > 0).map(|t| t.lag.p95_ms)),
    ("outbound lag p95", "ms", false, |x| x.outbound.as_ref().filter(|t| t.observed > 0).map(|t| t.lag.p95_ms)),
    ("read throughput", "q/s", true, |x| (x.read.queries > 0).then_some(x.read.per_s)),
    ("read p95", "ms", false, |x| (x.read.queries > 0).then_some(x.read.latency.p95_ms)),
];

#[derive(Clone, Copy, PartialEq)]
enum Dir {
    Hi,
    Lo,
    Text,
}

struct Col {
    label: String,
    dir: Dir,
}

fn col(label: &str, dir: Dir) -> Col {
    Col { label: label.to_string(), dir }
}

enum Cell {
    Num(Option<f64>, usize),
    /// A number to sort by, shown as its own HTML.
    Keyed(f64, String),
    Text(String, String),
}

struct TRow {
    fail: bool,
    cells: Vec<Cell>,
}

/// A table sorted best first by its main column, with rank and best-per-column marks; the
/// inline script re-sorts it on demand. Failed rows always stay at the bottom.
fn table(key: &str, cols: &[Col], main: usize, mut rows: Vec<TRow>) -> String {
    let dir = cols[main].dir;
    let val = |r: &TRow, i: usize| match &r.cells[i] {
        Cell::Num(v, _) => *v,
        Cell::Keyed(v, _) => Some(*v),
        Cell::Text(..) => None,
    };
    rows.sort_by(|x, y| {
        x.fail.cmp(&y.fail).then_with(|| match (val(x, main), val(y, main)) {
            (Some(a), Some(b)) => if dir == Dir::Hi { b.total_cmp(&a) } else { a.total_cmp(&b) },
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        })
    });
    let best: Vec<Option<f64>> = (0..cols.len())
        .map(|i| {
            let vs = rows.iter().filter(|r| !r.fail).filter_map(|r| val(r, i));
            match cols[i].dir {
                Dir::Hi => vs.fold(None, |m: Option<f64>, v| Some(m.map_or(v, |m| m.max(v)))),
                Dir::Lo => vs.fold(None, |m: Option<f64>, v| Some(m.map_or(v, |m| m.min(v)))),
                Dir::Text => None,
            }
        })
        .collect();
    let mut s = format!("<div class=\"sortctl\" data-for=\"{k}\">Sort: <button type=\"button\" data-mode=\"best\">Best first</button><button type=\"button\" data-mode=\"alpha\">Alphabetical</button></div><div class=\"scroll\"><table class=\"sortable\" data-key=\"{k}\" data-main=\"{m}\"><thead><tr><th class=\"rank\">#</th>", k = esc(key), m = main + 1);
    for (i, c) in cols.iter().enumerate() {
        let d = match c.dir { Dir::Hi => "hi", Dir::Lo => "lo", Dir::Text => "text" };
        let _ = write!(s, "<th data-dir=\"{d}\"{}>{} <span class=\"arrow\"></span></th>", if i == main { " class=\"main\"" } else { "" }, esc(&c.label));
    }
    s.push_str("</tr></thead><tbody>");
    let mut rank = 0;
    for r in &rows {
        let rk = if r.fail { "-".to_string() } else { rank += 1; rank.to_string() };
        let _ = write!(s, "<tr{}><td class=\"rank\">{rk}</td>", if r.fail { " class=\"fail\"" } else { "" });
        for (i, c) in r.cells.iter().enumerate() {
            let cls = if i == main { "main " } else { "" };
            match c {
                Cell::Num(Some(v), digits) => {
                    let is_best = !r.fail && best[i].is_some_and(|b| b == *v);
                    let _ = write!(s, "<td class=\"{cls}num{}\" data-v=\"{v}\">{v:.digits$}</td>", if is_best { " best" } else { "" });
                }
                Cell::Num(None, _) => {
                    let _ = write!(s, "<td class=\"{cls}num\">-</td>");
                }
                Cell::Keyed(v, html) => {
                    let is_best = !r.fail && best[i].is_some_and(|b| b == *v);
                    let _ = write!(s, "<td class=\"{cls}num{}\" data-v=\"{v}\">{html}</td>", if is_best { " best" } else { "" });
                }
                Cell::Text(html, sortkey) => {
                    let _ = write!(s, "<td class=\"{cls}txt\" data-s=\"{}\">{html}</td>", esc(sortkey));
                }
            }
        }
        s.push_str("</tr>");
    }
    s.push_str("</tbody></table></div>");
    s
}

fn txt(html: String, key: &str) -> Cell {
    Cell::Text(html, key.to_string())
}

/// One target's overview row before the common apps are known.
struct Line<'a> {
    cells: Vec<Cell>,
    apps_passed: usize,
    /// Read p95 under load per app the target passed.
    load: BTreeMap<&'a str, f64>,
    app_cells: Vec<Cell>,
}

fn overview(by_app: &BTreeMap<&str, BTreeMap<&str, Vec<&RunResult>>>) -> String {
    let mut targets: Vec<&str> = by_app.values().flat_map(|t| t.keys().copied()).collect();
    targets.sort();
    targets.dedup();
    let apps: Vec<&str> = by_app.keys().copied().collect();
    // The reference per app is its fastest target among those that passed it.
    let best: BTreeMap<&str, f64> = by_app
        .iter()
        .filter_map(|(a, ts)| ts.iter().map(|(t, rs)| Row { target: t, runs: rs.clone() }).filter(Row::passed).filter_map(|r| r.med(|x| Some(x.write.per_s))).reduce(f64::max).map(|b| (*a, b)))
        .collect();
    let mut cols = vec![col("target", Dir::Text), col("apps passed", Dir::Hi), col("score", Dir::Hi), col("read p95 under load ms", Dir::Lo)];
    cols.extend(apps.iter().map(|a| col(a, Dir::Hi)));
    let mut lines: Vec<Line> = Vec::new();
    for t in &targets {
        let mut cells = vec![txt(esc(t), t)];
        let mut ratios = Vec::new();
        let mut app_cells = Vec::new();
        let mut apps_passed = 0;
        let mut load = BTreeMap::new();
        for a in &apps {
            let Some(rs) = by_app[a].get(t) else {
                app_cells.push(txt("<span class=\"muted\">not run</span>".into(), ""));
                continue;
            };
            let row = Row { target: t, runs: rs.clone() };
            let (pass, planned) = row.reps();
            let (why, cls) = (esc(&row.why_not_passed()), row.reps_class());
            if let Some(v) = row.load_p95() {
                load.insert(*a, v);
            }
            match row.med(|x| Some(x.write.per_s)) {
                Some(v) if row.passed() => {
                    apps_passed += 1;
                    if let Some(b) = best.get(a).filter(|b| **b > 0.0) {
                        ratios.push(v / b);
                    }
                    app_cells.push(Cell::Keyed(v, format!("{v:.1} <span class=\"reps muted\">{pass}/{planned}</span>")));
                }
                Some(v) => app_cells.push(txt(format!("<span class=\"{cls}\" title=\"{why}\">{v:.1} <span class=\"reps\">{pass}/{planned}</span></span>"), "")),
                None => app_cells.push(txt(format!("<span class=\"bad\" title=\"{why}\">FAIL <span class=\"reps\">{pass}/{planned}</span></span>"), "")),
            }
        }
        let score = geo_mean(&ratios).map(|g| g * 100.0);
        cells.push(Cell::Keyed(rank_key(apps_passed, score), format!("{apps_passed}/{}", apps.len())));
        cells.push(Cell::Num(score, 0));
        lines.push(Line { cells, apps_passed, load, app_cells });
    }
    let common = common_apps(&apps, &lines.iter().filter(|l| l.apps_passed > 0).map(|l| &l.load).collect::<Vec<_>>());
    let mut rows = Vec::new();
    for Line { mut cells, apps_passed, load, app_cells } in lines {
        // A target that passed no app is unranked and takes no part in the comparison.
        let over_common: Vec<f64> = if apps_passed > 0 { common.iter().map(|a| load[a]).collect() } else { Vec::new() };
        cells.push(Cell::Num(geo_mean(&over_common), 1));
        cells.extend(app_cells);
        rows.push(TRow { fail: apps_passed == 0, cells });
    }
    let mut s = String::from(OVERVIEW_INTRO);
    if common.is_empty() {
        s.push_str(" Here no app with a mixed phase was passed by every ranked target, so the column is empty; each app's Mixed load table has the values per app.</p>");
    } else {
        let _ = write!(s, " Here: {} ({} of {} apps).</p>", esc(&common.join(", ")), common.len(), apps.len());
    }
    s.push_str(&table("overview", &cols, 1, rows));
    s.push_str("<h3>Fastest and slowest target per phase</h3>");
    let mut pcols = vec![col("app", Dir::Text)];
    pcols.extend(PHASES.iter().map(|(n, u, _, _)| col(&format!("{n} ({u})"), Dir::Text)));
    let mut prows = Vec::new();
    let mut wins: BTreeMap<(&str, &str), u32> = BTreeMap::new();
    let mut losses: BTreeMap<(&str, &str), u32> = BTreeMap::new();
    for (app, ts) in by_app {
        let mut cells = vec![txt(esc(app), app)];
        for (name, _, higher, get) in PHASES {
            let mut vals: Vec<(&str, f64)> = ts.iter().filter_map(|(t, rs)| Row { target: t, runs: rs.clone() }.med(get).map(|v| (*t, v))).collect();
            if vals.len() < 2 {
                cells.push(txt("<span class=\"muted\">-</span>".into(), ""));
                continue;
            }
            vals.sort_by(|a, b| a.1.total_cmp(&b.1));
            let (best, worst) = if *higher { (vals[vals.len() - 1], vals[0]) } else { (vals[0], vals[vals.len() - 1]) };
            *wins.entry((name, best.0)).or_default() += 1;
            *losses.entry((name, worst.0)).or_default() += 1;
            cells.push(txt(format!("<span class=\"ok\">{}</span> {}<br><span class=\"bad\">{}</span> {}", esc(best.0), num(best.1), esc(worst.0), num(worst.1)), best.0));
        }
        prows.push(TRow { fail: false, cells });
    }
    s.push_str("<p class=\"muted\">Per app: the fastest target (green) and the slowest (red), with their medians.</p>");
    s.push_str(&table("phases", &pcols, 0, prows));
    s.push_str("<ul>");
    for (name, _, _, _) in PHASES {
        let top = |m: &BTreeMap<(&str, &str), u32>| {
            let mut v: Vec<(&str, u32)> = m.iter().filter(|((p, _), _)| p == name).map(|((_, t), n)| (*t, *n)).collect();
            v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
            v.first().map(|(t, n)| format!("{t} ({n} apps)"))
        };
        if let (Some(w), Some(l)) = (top(&wins), top(&losses)) {
            let _ = write!(s, "<li>{}: fastest most often {}, slowest most often {}</li>", esc(name), esc(&w), esc(&l));
        }
    }
    s.push_str("</ul></section>");
    s
}

fn num(v: f64) -> String {
    if v >= 100.0 { format!("{v:.0}") } else if v >= 10.0 { format!("{v:.1}") } else { format!("{v:.2}") }
}

/// A horizontal bar chart, best target on top.
fn bars(title: &str, unit: &str, data: &[(String, Option<f64>)], higher_is_better: bool) -> String {
    let max = data.iter().filter_map(|d| d.1).fold(0.0_f64, f64::max);
    if max <= 0.0 {
        return String::new();
    }
    let mut data = data.to_vec();
    data.sort_by(|a, b| match (a.1, b.1) {
        (Some(x), Some(y)) => if higher_is_better { y.total_cmp(&x) } else { x.total_cmp(&y) },
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    });
    let h = 34 * data.len() + 8;
    let mut s = format!("<figure class=\"chart\"><figcaption>{} <span class=\"muted\">({}, {})</span></figcaption><div class=\"scroll\"><svg viewBox=\"0 0 1000 {h}\" role=\"img\" aria-label=\"{}\">", esc(title), esc(unit), if higher_is_better { "longer is better" } else { "shorter is better" }, esc(title));
    for (i, (label, v)) in data.iter().enumerate() {
        let y = 4 + i * 34;
        let w = v.map(|v| (v / max * 640.0).max(1.0)).unwrap_or(0.0);
        let _ = write!(s, "<text x=\"200\" y=\"{}\" class=\"lbl\" text-anchor=\"end\">{}</text>", y + 20, esc(label));
        let _ = write!(s, "<rect x=\"212\" y=\"{y}\" width=\"{w:.1}\" height=\"26\" rx=\"3\" class=\"bar\"/>");
        let _ = write!(s, "<text x=\"{:.1}\" y=\"{}\" class=\"val\">{}</text>", 220.0 + w, y + 20, v.map(num).unwrap_or_else(|| "n/a".into()));
    }
    s.push_str("</svg></div></figure>");
    s
}

pub fn render(runs: &[RunResult], label: &str, planned_repeats: Option<u32>) -> String {
    crate::machine::plain_dashes(&render_page(runs, label, planned_repeats))
}

fn render_page(runs: &[RunResult], label: &str, planned_repeats: Option<u32>) -> String {
    // Results older than the plan field take the plan given at render time, if any.
    let unrecorded = runs.iter().filter(|r| r.repeats_planned == 0).count();
    let filled: Vec<RunResult> = runs.iter().cloned().map(|mut r| if r.repeats_planned == 0 { r.repeats_planned = planned_repeats.unwrap_or(0); r } else { r }).collect();
    let runs = &filled[..];
    let mut by_app: BTreeMap<&str, BTreeMap<&str, Vec<&RunResult>>> = BTreeMap::new();
    for r in runs {
        by_app.entry(&r.app).or_default().entry(&r.target).or_default().push(r);
    }
    let noisy = runs.iter().filter(|r| r.noisy).count();
    let failed = runs.iter().filter(|r| !good(r)).count();
    let missing: usize = by_app.values().flat_map(|ts| ts.iter()).map(|(t, rs)| Row { target: t, runs: rs.clone() }.missing()).sum();
    let mut body = String::new();
    let m = runs.iter().map(|r| &r.machine_before).find(|m| m.cpus > 0);
    let _ = write!(
        body,
        "<header><h1>ESDM speed benchmark</h1><p class=\"muted\">{} · {} runs · {} apps · {} noisy · {} failed verification{}</p>{}</header>",
        esc(label),
        runs.len(),
        by_app.len(),
        noisy,
        failed,
        if missing > 0 { format!(" · {missing} planned repeats not run") } else { String::new() },
        m.map(|m| format!("<p class=\"muted\">{} · {} CPUs · {:.0} GiB RAM · kernel {}</p>", esc(&m.cpu_model), m.cpus, m.mem_total_gib, esc(&m.kernel))).unwrap_or_default()
    );
    let in_memory = runs.iter().filter(|r| r.stores_in_memory).count();
    if in_memory > 0 {
        let _ = write!(body, "<p class=\"warn\">{in_memory} of {} runs had the data of their stores in memory (<code>--stores-in-memory</code>). Their speeds do not compare with runs on a disk.</p>", runs.len());
    }
    let power = runs.iter().filter(|r| !r.power_warnings.is_empty()).count();
    if power > 0 {
        let _ = write!(body, "<p class=\"warn\">{power} of {} runs were on battery, or the power state changed during them. Their speeds do not compare with runs on mains power.</p>", runs.len());
    }
    if noisy > 0 {
        body.push_str("<p class=\"warn\">Some runs started while the resource check did not say GO, or were not on steady mains power. Their numbers are marked <span class=\"tag noisy\">noisy</span>; compare them with care.</p>");
    }
    if missing > 0 {
        let _ = write!(body, "<p class=\"warn\">Incomplete result set: {missing} planned repeats have no result (the matrix was interrupted, or a run did not start). An app counts as passed only when every planned repeat ran and passed, so such cells show passed/planned (<span class=\"part\">2/3</span>) and do not count.</p>");
    }
    match planned_repeats {
        Some(n) if unrecorded > 0 => {
            let _ = write!(body, "<p class=\"warn\">{unrecorded} runs were recorded before each result stored its planned repeats; {n} planned repeats per app and target were given when this page was rendered (<code>--planned-repeats {n}</code>).</p>");
        }
        None if unrecorded > 0 => {
            let _ = write!(body, "<p class=\"warn\">{unrecorded} runs were recorded before each result stored its planned repeats. For them the page cannot tell an interrupted set from a complete one and shows passed/run; render with <code>--planned-repeats</code> to state the plan.</p>");
        }
        _ => {}
    }
    body.push_str(DEFINITIONS);
    body.push_str(&overview(&by_app));
    for (app, targets) in &by_app {
        let rows: Vec<Row> = targets.iter().map(|(t, rs)| Row { target: t, runs: rs.clone() }).collect();
        let wl = &rows.iter().flat_map(|r| r.runs.iter()).find(|x| x.workload.commands > 0).unwrap_or(&rows[0].runs[0]).workload;
        let _ = write!(body, "<section><h2>{}</h2><p class=\"muted\">{} · scale {} · seed {} · {} commands ({} refusals expected) · {} queries</p>", esc(app), esc(&wl.description), wl.scale, wl.seed, wl.commands, wl.expected_refusals, wl.queries);
        let target_cell = |r: &Row| {
            let noisy = r.runs.iter().any(|x| x.noisy);
            txt(format!("{}{}", esc(r.target), if noisy { " <span class=\"tag noisy\">noisy</span>" } else { "" }), r.target)
        };
        let verify_cell = |r: &Row| {
            let (pass, planned) = r.reps();
            txt(format!("<span class=\"{}\" title=\"{}\">{pass}/{planned}</span>", r.reps_class(), esc(&r.why_not_passed())), "")
        };
        let wcols = [
            col("target", Dir::Text), col("verify", Dir::Text), col("build s", Dir::Lo), col("boot s", Dir::Lo), col("write cmd/s", Dir::Hi),
            col("p50 ms", Dir::Lo), col("p95 ms", Dir::Lo), col("p99 ms", Dir::Lo), col("max ms", Dir::Lo), col("unexpected", Dir::Lo),
            col("drain s", Dir::Lo), col("projection writes/s", Dir::Hi), col("catch-up s", Dir::Lo), col("timer lag p95 ms", Dir::Lo), col("outbound lag p95 ms", Dir::Lo), col("note", Dir::Text),
        ];
        let wrows: Vec<TRow> = rows
            .iter()
            .map(|r| {
                let unexpected: u64 = r.runs.iter().filter(|x| good(x)).map(|x| x.write.unexpected + x.write.errors + x.write.unanswered + x.write.await_timeouts + x.read.unexpected + x.read.errors + x.mixed.as_ref().map_or(0, |m| m.read_unexpected + m.read_errors + m.write_unexpected + m.write_errors + m.write_unanswered + m.await_timeouts)).sum();
                let any_good = r.runs.iter().any(|x| good(x));
                TRow {
                    fail: !any_good,
                    cells: vec![
                        target_cell(r),
                        verify_cell(r),
                        Cell::Num(r.med(|x| Some(x.build_s)), 1),
                        Cell::Num(r.med(|x| Some(x.boot_s)), 1),
                        Cell::Num(r.med(|x| Some(x.write.per_s)), 1),
                        Cell::Num(r.med(|x| Some(x.write.latency.p50_ms)), 1),
                        Cell::Num(r.med(|x| Some(x.write.latency.p95_ms)), 1),
                        Cell::Num(r.med(|x| Some(x.write.latency.p99_ms)), 1),
                        Cell::Num(r.med(|x| Some(x.write.latency.max_ms)), 0),
                        Cell::Num(any_good.then_some(unexpected as f64), 0),
                        Cell::Num(r.med(|x| x.drain.as_ref().and_then(|d| d.drain_s)), 2),
                        Cell::Num(r.med(|x| x.drain.as_ref().and_then(|d| d.projection_per_s)), 0),
                        Cell::Num(r.med(|x| x.catchup_s), 2),
                        Cell::Num(r.med(|x| x.timers.as_ref().filter(|t| t.observed > 0).map(|t| t.lag.p95_ms)), 0),
                        Cell::Num(r.med(|x| x.outbound.as_ref().filter(|t| t.observed > 0).map(|t| t.lag.p95_ms)), 0),
                        txt(
                            r.failure()
                                .map(|e| format!("<span class=\"bad\">FAIL: {}</span>", esc(&e)))
                                .into_iter()
                                .chain(r.unfinished().map(|u| format!("<span class=\"part\">Incomplete: {}</span>", esc(&u))))
                                .chain(r.notes().iter().map(|n| format!("<span class=\"noisy-text\">Generator issue: {}</span>", esc(n))))
                                .collect::<Vec<_>>()
                                .join("<br>"),
                            "",
                        ),
                    ],
                }
            })
            .collect();
        body.push_str("<h3>Write side</h3>");
        body.push_str(&table(&format!("{app}-write"), &wcols, 4, wrows));
        if rows.iter().any(|r| r.runs.iter().any(|x| x.read.queries > 0)) {
            let rcols = [col("target", Dir::Text), col("verify", Dir::Text), col("read q/s", Dir::Hi), col("p50 ms", Dir::Lo), col("p95 ms", Dir::Lo), col("p99 ms", Dir::Lo)];
            let rrows: Vec<TRow> = rows
                .iter()
                .map(|r| TRow {
                    fail: !r.runs.iter().any(|x| good(x)),
                    cells: vec![
                        target_cell(r),
                        verify_cell(r),
                        Cell::Num(r.med(|x| (x.read.queries > 0).then_some(x.read.per_s)), 1),
                        Cell::Num(r.med(|x| (x.read.queries > 0).then_some(x.read.latency.p50_ms)), 1),
                        Cell::Num(r.med(|x| (x.read.queries > 0).then_some(x.read.latency.p95_ms)), 1),
                        Cell::Num(r.med(|x| (x.read.queries > 0).then_some(x.read.latency.p99_ms)), 1),
                    ],
                })
                .collect();
            body.push_str("<h3>Read side</h3>");
            body.push_str(&table(&format!("{app}-read"), &rcols, 4, rrows));
        }
        if rows.iter().any(|r| r.runs.iter().any(|x| x.mixed.is_some())) {
            let mcols = [
                col("target", Dir::Text), col("verify", Dir::Text), col("read q/s", Dir::Hi), col("read p50 ms", Dir::Lo), col("read p95 ms", Dir::Lo),
                col("read p99 ms", Dir::Lo), col("read p95 alone ms", Dir::Lo), col("slowdown x", Dir::Lo), col("write cmd/s", Dir::Hi), col("write p50 ms", Dir::Lo),
                col("write p95 ms", Dir::Lo), col("freshness p50 ms", Dir::Lo), col("freshness p95 ms", Dir::Lo), col("freshness seen %", Dir::Hi), col("mix", Dir::Text),
            ];
            let mrows: Vec<TRow> = rows
                .iter()
                .map(|r| {
                    let mx = |g: fn(&MixedPhase) -> Option<f64>| r.med(|x| x.mixed.as_ref().and_then(g));
                    let under = mx(|m| (m.reads > 0).then_some(m.read_latency.p95_ms));
                    let alone = r.med(|x| (x.read.queries > 0).then_some(x.read.latency.p95_ms));
                    let mix = r.runs.iter().find_map(|x| x.mixed.as_ref().map(|m| format!("{} at {}", m.mix, m.concurrency))).unwrap_or_default();
                    TRow {
                        fail: !r.runs.iter().any(|x| good(x)),
                        cells: vec![
                            target_cell(r),
                            verify_cell(r),
                            Cell::Num(mx(|m| (m.reads > 0).then_some(m.read_per_s)), 1),
                            Cell::Num(mx(|m| (m.reads > 0).then_some(m.read_latency.p50_ms)), 1),
                            Cell::Num(under, 1),
                            Cell::Num(mx(|m| (m.reads > 0).then_some(m.read_latency.p99_ms)), 1),
                            Cell::Num(alone, 1),
                            Cell::Num(under.zip(alone).filter(|(_, a)| *a > 0.0).map(|(u, a)| u / a), 2),
                            Cell::Num(mx(|m| (m.writes > 0).then_some(m.write_per_s)), 1),
                            Cell::Num(mx(|m| (m.writes > 0).then_some(m.write_latency.p50_ms)), 1),
                            Cell::Num(mx(|m| (m.writes > 0).then_some(m.write_latency.p95_ms)), 1),
                            Cell::Num(mx(|m| (m.freshness.observed > 0).then_some(m.freshness.lag.p50_ms)), 0),
                            Cell::Num(mx(|m| (m.freshness.observed > 0).then_some(m.freshness.lag.p95_ms)), 0),
                            Cell::Num(mx(|m| (m.freshness.tracked > 0).then(|| 100.0 * m.freshness.observed as f64 / m.freshness.tracked as f64)), 0),
                            txt(esc(&mix), &mix),
                        ],
                    }
                })
                .collect();
            body.push_str("<h3>Mixed load</h3><p class=\"muted\">Reads and writes at once at one total concurrency, started once the read side drained the write phase's backlog. Read p95 alone comes from the separate read phase; slowdown is under load divided by alone. Freshness: from a write's answer until a read shows it, on a caught-up read side; a write not seen within 30 s counts only in \"seen %\", so a low share means the read side fell behind; sampled per write kind on a key\'s last accepted write only, as a later write of the key could hide the effect (\"superseded\" in the run JSON); lists without a filter or with a page cap are paged through (users, trials, manufacturing requests, search); external-systems has no read side. Runs recorded before the drain was measured (drain shows -) started this phase without waiting, so their freshness still holds the write backlog.</p>");
            body.push_str(&table(&format!("{app}-mixed"), &mcols, 4, mrows));
        }
        body.push_str("<p class=\"muted\">Medians over the repeats that passed verification; the verify column shows passed/planned repeats. Drain, projection rate, catch-up, freshness: see \"How to read the numbers\" at the top.</p><div class=\"charts\">");
        body.push_str(&bars("Write throughput", "commands/s", &rows.iter().map(|r| (r.target.to_string(), r.med(|x| Some(x.write.per_s)))).collect::<Vec<_>>(), true));
        body.push_str(&bars("Write latency p95", "ms", &rows.iter().map(|r| (r.target.to_string(), r.med(|x| Some(x.write.latency.p95_ms)))).collect::<Vec<_>>(), false));
        if rows.iter().any(|r| r.runs.iter().any(|x| x.read.queries > 0)) {
            body.push_str(&bars("Read latency p95", "ms", &rows.iter().map(|r| (r.target.to_string(), r.med(|x| (x.read.queries > 0).then_some(x.read.latency.p95_ms)))).collect::<Vec<_>>(), false));
        }
        body.push_str(&bars("Backlog drain after the write phase", "s", &rows.iter().map(|r| (r.target.to_string(), r.med(|x| x.drain.as_ref().and_then(|d| d.drain_s)))).collect::<Vec<_>>(), false));
        body.push_str(&bars("Projection rate while draining", "writes/s", &rows.iter().map(|r| (r.target.to_string(), r.med(|x| x.drain.as_ref().and_then(|d| d.projection_per_s)))).collect::<Vec<_>>(), true));
        body.push_str(&bars("Final catch-up", "s", &rows.iter().map(|r| (r.target.to_string(), r.med(|x| x.catchup_s))).collect::<Vec<_>>(), false));
        body.push_str("</div>");
        for r in &rows {
            for run in &r.runs {
                body.push_str(&details(run));
            }
        }
        body.push_str("</section>");
    }
    format!("{HEAD}{body}<footer class=\"muted\">Generated by esdm-bench. Every number comes from the run JSON files next to the results; nothing on this page is fetched from the network.</footer></main><script>{SCRIPT}</script></body></html>")
}

fn kind_table(title: &str, kinds: &BTreeMap<String, crate::stats::Lat>, key: &str) -> String {
    if kinds.is_empty() {
        return String::new();
    }
    let cols = [col("kind", Dir::Text), col("n", Dir::Hi), col("p50 ms", Dir::Lo), col("p95 ms", Dir::Lo), col("p99 ms", Dir::Lo), col("max ms", Dir::Lo)];
    let rows = kinds
        .iter()
        .map(|(k, l)| TRow { fail: false, cells: vec![txt(esc(k), k), Cell::Num(Some(l.n as f64), 0), Cell::Num(Some(l.p50_ms), 1), Cell::Num(Some(l.p95_ms), 1), Cell::Num(Some(l.p99_ms), 1), Cell::Num(Some(l.max_ms), 0)] })
        .collect();
    format!("<h4>{}</h4>{}", esc(title), table(key, &cols, 3, rows))
}

fn details(r: &RunResult) -> String {
    let mut s = format!(
        "<details><summary>{} · repeat {} · {} {}{}</summary>",
        esc(&r.target),
        r.repeat,
        esc(&r.started),
        if r.verify_pass { "<span class=\"tag ok\">verified</span>" } else { "<span class=\"tag bad\">not verified</span>" },
        if r.noisy { " <span class=\"tag noisy\">noisy</span>" } else { "" }
    );
    if let Some(e) = &r.error {
        let _ = write!(s, "<pre class=\"bad\">{}</pre>", esc(e));
    }
    for n in &r.notes {
        let _ = write!(s, "<p class=\"noisy-text\">Generator issue: {}</p>", esc(n));
    }
    for n in &r.power_warnings {
        let _ = write!(s, "<p class=\"noisy-text\">Power: {}</p>", esc(n));
    }
    let m = &r.machine_before;
    let psi: Vec<String> = m.psi.iter().map(|(k, v)| format!("{k} {:.2}/{:.2}", v[0], v[1])).collect();
    let _ = write!(
        s,
        "<p class=\"small\">Source {} · machine before: load {:.2} {:.2} {:.2}, {:.1} GiB free RAM, swap {:.1} GiB, disk {} GB free, {} containers, power {}, verdict {} {} · PSI avg10/avg60: {}</p>",
        esc(&r.source),
        m.load[0], m.load[1], m.load[2], m.mem_available_gib, m.swap_used_gib, m.disk_free_gb, m.running_containers, esc(&m.power.to_string()), esc(&m.verdict), esc(&m.verdict_reasons), esc(&psi.join(", "))
    );
    let w = &r.write;
    let _ = write!(
        s,
        "<p class=\"small\">Write: {} commands in {:.2} s ({:.1}/s) · {} ok, {} refused as expected, {} unexpected, {} errors, {} without an answer in time ({} skipped behind them), {} awaits (p95 {:.0} ms), {} await timeouts, {} conflict retries · statuses {}</p>",
        w.commands, w.wall_s, w.per_s, w.ok, w.expected_refusals, w.unexpected, w.errors, w.unanswered, w.skipped_behind_unanswered, w.awaits, w.await_wait.p95_ms, w.await_timeouts, w.conflict_retries,
        esc(&w.status_counts.iter().map(|(k, v)| format!("{k}: {v}")).collect::<Vec<_>>().join(", "))
    );
    if let Some(d) = &r.drain {
        let f = |v: Option<f64>, digits: usize| v.map_or("-".to_string(), |v| format!("{v:.digits$}"));
        let _ = write!(
            s,
            "<p class=\"small\">Drain ({}): {} of {} markers seen, backlog {} of {} accepted writes, drained in {} s, {} writes/s</p>",
            esc(&d.method), d.markers_seen, d.markers, d.backlog.map_or("-".to_string(), |b| b.to_string()), d.accepted, f(d.drain_s, 2), f(d.projection_per_s, 0)
        );
    }
    if let Some(t) = &r.timers {
        let hop = t.due_after_answer.as_ref().map(|h| format!(" · due after the answer: p50 {:.0} ms, p95 {:.0} ms (the loan showing)", h.p50_ms, h.p95_ms)).unwrap_or_default();
        let _ = write!(
            s,
            "<p class=\"small\">Timers: {} of {} seen ({} only by a gated await), lag from the due moment p50 {:.0} ms, p95 {:.0} ms, max {:.0} ms (poll every 250 ms){hop}</p>",
            t.observed, t.tracked, t.seen_by_await_only, t.lag.p50_ms, t.lag.p95_ms, t.lag.max_ms
        );
    }
    if let Some(t) = &r.outbound {
        let _ = write!(s, "<p class=\"small\">Outbound: {} of {} delivered, lag p50 {:.0} ms, p95 {:.0} ms, max {:.0} ms</p>", t.observed, t.tracked, t.lag.p50_ms, t.lag.p95_ms, t.lag.max_ms);
    }
    let losses: Vec<_> = w.capture_losses.iter().chain(r.mixed.iter().flat_map(|m| m.capture_losses.iter())).collect();
    if !losses.is_empty() {
        s.push_str("<p class=\"small\">First lost captures (a later command needed them):</p><ul class=\"small\">");
        for l in losses {
            let src = l.source_answer.as_ref().map(|a| format!(" · source {} #{} answered {}: {}", esc(&a.kind), a.seq, a.got, esc(&a.body))).unwrap_or_default();
            let _ = write!(s, "<li>{} (#{} {}): {}{src}</li>", esc(&l.capture), l.seq, esc(&l.kind), esc(&l.cause));
        }
        s.push_str("</ul>");
    }
    if let Some(m) = &r.mixed {
        let _ = write!(
            s,
            "<p class=\"small\">Mixed {} at {}: {} reads ({:.1}/s, p95 {:.1} ms), {} writes ({:.1}/s, p95 {:.1} ms) in {:.2} s · {} read and {} write unexpected, {} await timeouts · freshness {} of {} seen, p95 {:.0} ms</p>",
            esc(&m.mix), m.concurrency, m.reads, m.read_per_s, m.read_latency.p95_ms, m.writes, m.write_per_s, m.write_latency.p95_ms, m.wall_s,
            m.read_unexpected + m.read_errors, m.write_unexpected + m.write_errors + m.write_unanswered, m.await_timeouts, m.freshness.observed, m.freshness.tracked, m.freshness.lag.p95_ms
        );
    }
    s.push_str(&kind_table("Write latency per command", &w.by_kind, &format!("{}-{}-{}-wk", r.app, r.target, r.repeat)));
    s.push_str(&kind_table("Read latency per query", &r.read.by_kind, &format!("{}-{}-{}-rk", r.app, r.target, r.repeat)));
    s.push_str("<h4>Correctness</h4><ul class=\"small\">");
    for c in &r.verify {
        let _ = write!(s, "<li class=\"{}\"><b>{}</b>: {}</li>", if c.pass { "ok" } else { "bad" }, esc(&c.name), esc(&c.detail));
    }
    s.push_str("</ul>");
    let samples: Vec<_> = w.samples.iter().chain(r.read.samples.iter()).collect();
    if !samples.is_empty() {
        s.push_str("<h4>Unexpected answers (samples)</h4><div class=\"scroll\"><table class=\"small\"><thead><tr><th>seq</th><th>kind</th><th>expected</th><th>got</th><th>body</th></tr></thead><tbody>");
        for u in samples {
            let _ = write!(s, "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td><code>{}</code></td></tr>", u.seq, esc(&u.kind), u.expect, u.got, esc(&u.body));
        }
        s.push_str("</tbody></table></div>");
    }
    s.push_str("</details>");
    s
}
/// The ranking rule in one sentence, then what each overview cell holds.
const OVERVIEW_INTRO: &str = "<section><h2>Overview</h2><p class=\"muted\"><b>Ranking: targets are ordered by apps passed first and by score only among targets that passed the same number of apps; an app counts as passed only when every planned repeat ran and passed verification.</b> \
So a failed, flaky, unfinished or not run app always counts against a target, and no speed is traded against correctness: a penalty would need an exchange rate between the two, and any rate would be arbitrary. \
App columns: median write throughput (commands/s) over the repeats that passed verification, then passed/planned repeats; red when a repeat failed, amber when planned repeats have no result (hover for the reason), FAIL when none passed. \
Score: geometric mean of each app's throughput relative to that app's fastest target that passed it (100 = fastest everywhere), over the apps the target passed; it says nothing about the other apps, so compare it only next to the same apps passed. \
<b>Read p95 under load: the geometric mean, over one app set shared by all targets, of each app's median read p95 in the mixed phase; the set holds the apps with a mixed phase that every ranked target (one that passed at least one app) passed, so an app that any of them failed, did not finish or did not run is left out for every target.</b>";

/// One line per metric, so every column header has a definition on the page.
const DEFINITIONS: &str = "<section><h2>How to read the numbers</h2><ul class=\"small\">\
<li><b>write cmd/s</b>: commands answered per second in the write phase, the workload minus its last writes (higher is better).</li>\
<li><b>write p50/p95/p99 ms</b>: time from sending a command until its answer, retries after a lost optimistic lock included (lower is better).</li>\
<li><b>drain s</b>: after the write phase, time from its last answer until the read side shows the newest write-phase writes (marker writes the app's probes can see); how long the backlog takes to empty (lower is better).</li>\
<li><b>projection writes/s</b>: the backlog (accepted writes not yet visible when the write phase ended) divided by the drain time, so how fast the read side applies writes; a dash means it kept up and there was no backlog to time (higher is better).</li>\
<li><b>freshness p50/p95 ms</b>: in the mixed phase, which starts only after the drain, time from a write's answer until a read shows it; steady-state freshness under load (lower is better).</li>\
<li><b>catch-up s</b>: after the mixed phase, time from the last write's answer until the read side shows the expected end totals (lower is better).</li>\
<li><b>timer lag p95 ms</b>: from a timer's due moment (answer + delay, or for a past date the moment its loan first shows) until its effect shows, seen by the 250 ms poll or by the await of the step gated on it, whichever is first (lower is better).</li>\
<li><b>outbound lag p95 ms</b>: from a write's answer until the outbound mock receives its call (lower is better).</li>\
<li><b>read q/s, read p95 ms</b>: the read phase alone after everything settled; under load: the same queries in the mixed phase.</li>\
</ul></section>";

const HEAD: &str = r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>ESDM Bench Report</title>
<style>
:root { --bg:#f7f7f4; --fg:#1d1f21; --muted:#5a5e63; --line:#d9d9d2; --card:#ffffff; --bar:#2f6f8f; --ok:#1b7f3b; --bad:#b3261e; --noisy:#8a5a00; --noisy-bg:#fff1d6; --hl:#eef3f6; }
@media (prefers-color-scheme: dark) { :root:not([data-theme="light"]) { --bg:#16181a; --fg:#e8e6e1; --muted:#a6aaae; --line:#33373b; --card:#1f2225; --bar:#6fb3d2; --ok:#6fcf8f; --bad:#ff8a80; --noisy:#ffcc80; --noisy-bg:#3a2c12; --hl:#262b30; } }
:root[data-theme="dark"] { --bg:#16181a; --fg:#e8e6e1; --muted:#a6aaae; --line:#33373b; --card:#1f2225; --bar:#6fb3d2; --ok:#6fcf8f; --bad:#ff8a80; --noisy:#ffcc80; --noisy-bg:#3a2c12; --hl:#262b30; }
* { box-sizing:border-box; }
body { margin:0; background:var(--bg); color:var(--fg); font:18px/1.55 system-ui, -apple-system, "Segoe UI", sans-serif; }
main { max-width:1400px; margin:0 auto; padding:28px 16px 56px; }
h1 { font-size:2rem; margin:0 0 6px; } h2 { font-size:1.6rem; margin:36px 0 6px; } h3 { font-size:1.25rem; margin:24px 0 6px; } h4 { margin:18px 0 6px; font-size:1.05rem; }
.muted { color:var(--muted); } .small { font-size:16px; }
section { background:var(--card); border:1px solid var(--line); border-radius:8px; padding:10px 20px 20px; margin-top:24px; }
.scroll { overflow-x:auto; }
table { border-collapse:collapse; font-variant-numeric:tabular-nums; }
th, td { padding:10px 14px; border-bottom:1px solid var(--line); white-space:nowrap; vertical-align:top; }
td.num { text-align:right; font-size:20px; }
td.main { font-size:24px; background:var(--hl); }
td.best { font-weight:700; }
td.txt { text-align:left; }
td.rank, th.rank { text-align:right; color:var(--muted); font-size:18px; }
th { font-weight:600; color:var(--muted); font-size:16px; text-align:right; cursor:pointer; user-select:none; }
th[data-dir="text"] { text-align:left; }
th.main { color:var(--fg); }
th .arrow { font-size:14px; }
tr.fail td { opacity:.75; }
td code { white-space:pre-wrap; word-break:break-all; font-size:15px; }
.reps { font-size:15px; margin-left:4px; }
.ok { color:var(--ok); } .bad { color:var(--bad); } .part { color:var(--noisy); } .noisy-text { color:var(--noisy); white-space:normal; }
.tag { display:inline-block; font-size:14px; padding:0 6px; border-radius:4px; border:1px solid currentColor; }
.tag.noisy { color:var(--noisy); background:var(--noisy-bg); }
.warn { background:var(--noisy-bg); color:var(--fg); padding:10px 14px; border-radius:6px; }
.sortctl { margin:6px 0; font-size:16px; color:var(--muted); }
.sortctl button { font:inherit; font-size:16px; margin-left:6px; padding:3px 10px; border:1px solid var(--line); border-radius:5px; background:var(--card); color:var(--fg); cursor:pointer; }
.sortctl button.on { border-color:var(--bar); color:var(--bar); font-weight:600; }
.charts { display:grid; grid-template-columns:1fr; gap:18px; margin-top:14px; }
figure.chart { margin:0; } figcaption { font-size:18px; font-weight:600; }
figure.chart svg { width:100%; min-width:760px; height:auto; } .bar { fill:var(--bar); } .lbl, .val { fill:var(--fg); font-size:17px; }
details { margin-top:10px; border-top:1px solid var(--line); padding-top:8px; } summary { cursor:pointer; }
pre { white-space:pre-wrap; font-size:15px; }
footer { margin-top:28px; }
</style></head><body><main>"#;

/// Re-sorts tables on click and keeps each table's choice in localStorage.
const SCRIPT: &str = r#"
(function () {
  var coll = new Intl.Collator('de', { sensitivity: 'base', numeric: true });
  function load(k) { try { return JSON.parse(localStorage.getItem('esdm-bench-sort:' + k)); } catch (e) { return null; } }
  function save(k, v) { try { localStorage.setItem('esdm-bench-sort:' + k, JSON.stringify(v)); } catch (e) {} }
  function cellVal(tr, i) { var td = tr.children[i]; if (!td) return null; var v = td.getAttribute('data-v'); return v === null ? null : parseFloat(v); }
  function cellText(tr, i) { var td = tr.children[i]; if (!td) return ''; var s = td.getAttribute('data-s'); return s !== null && s !== '' ? s : td.textContent.trim(); }
  function apply(table, st) {
    var ths = table.tHead.rows[0].cells, tb = table.tBodies[0];
    var rows = Array.prototype.slice.call(tb.rows);
    var col = st.mode === 'alpha' ? 1 : st.col;
    var dir = ths[col].getAttribute('data-dir');
    rows.sort(function (a, b) {
      var fa = a.classList.contains('fail'), fb = b.classList.contains('fail');
      if (fa !== fb) return fa ? 1 : -1;
      var r;
      if (st.mode === 'alpha' || dir === 'text') {
        r = coll.compare(cellText(a, col), cellText(b, col));
      } else {
        var va = cellVal(a, col), vb = cellVal(b, col);
        if (va === null && vb === null) r = 0; else if (va === null) return 1; else if (vb === null) return -1;
        else r = dir === 'hi' ? vb - va : va - vb;
      }
      if (st.rev) r = -r;
      return r || coll.compare(cellText(a, 1), cellText(b, 1));
    });
    var n = 0;
    rows.forEach(function (tr) { tb.appendChild(tr); tr.cells[0].textContent = tr.classList.contains('fail') ? '-' : String(++n); });
    for (var i = 1; i < ths.length; i++) {
      var a = ths[i].querySelector('.arrow');
      if (a) a.textContent = (st.mode !== 'alpha' && i === col) || (st.mode === 'alpha' && i === 1) ? (st.rev ? '▲' : '▼') : '';
    }
    var ctl = document.querySelector('.sortctl[data-for="' + table.getAttribute('data-key') + '"]');
    if (ctl) ctl.querySelectorAll('button').forEach(function (b) { b.classList.toggle('on', b.getAttribute('data-mode') === st.mode); });
  }
  document.querySelectorAll('table.sortable').forEach(function (table) {
    var key = table.getAttribute('data-key'), main = parseInt(table.getAttribute('data-main'), 10);
    var st = load(key) || { mode: 'best', col: main, rev: false };
    if (!table.tHead.rows[0].cells[st.col]) st = { mode: 'best', col: main, rev: false };
    apply(table, st);
    Array.prototype.forEach.call(table.tHead.rows[0].cells, function (th, i) {
      if (i === 0) return;
      th.addEventListener('click', function () {
        st = st.mode === 'best' && st.col === i ? { mode: 'best', col: i, rev: !st.rev } : { mode: 'best', col: i, rev: false };
        apply(table, st); save(key, st);
      });
    });
    var ctl = document.querySelector('.sortctl[data-for="' + key + '"]');
    if (ctl) ctl.querySelectorAll('button').forEach(function (b) {
      b.addEventListener('click', function () {
        st = b.getAttribute('data-mode') === 'alpha' ? { mode: 'alpha', col: 1, rev: false } : { mode: 'best', col: main, rev: false };
        apply(table, st); save(key, st);
      });
    });
  });
})();
"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn run(app: &str, target: &str, repeat: u32, per_s: f64, pass: bool) -> RunResult {
        let mut r = RunResult { app: app.into(), target: target.into(), repeat, verify_pass: pass, ..Default::default() };
        r.write.per_s = per_s;
        r
    }

    fn repeats(app: &str, target: &str, per_s: f64, pass: [bool; 3]) -> Vec<RunResult> {
        pass.iter().enumerate().map(|(i, p)| run(app, target, i as u32 + 1, per_s, *p)).collect()
    }

    /// Every run of the set stores this plan, as a matrix run does.
    fn planned(mut runs: Vec<RunResult>, n: u32) -> Vec<RunResult> {
        runs.iter_mut().for_each(|r| r.repeats_planned = n);
        runs
    }

    /// One passing or failing run with a mixed phase whose read p95 is `p95` ms.
    fn loaded(app: &str, target: &str, repeat: u32, p95: f64, pass: bool) -> RunResult {
        let mut r = run(app, target, repeat, 100.0, pass);
        let mut m = MixedPhase { reads: 100, ..Default::default() };
        m.read_latency.p95_ms = p95;
        r.mixed = Some(m);
        r
    }

    /// The overview's "read p95 under load" value of one target (to 6 decimals), None for a dash.
    fn load_col(rows: &[(String, f64, String)], target: &str) -> Option<f64> {
        let tr = &rows.iter().find(|r| r.0 == target).unwrap().2;
        let td = tr.split("<td").nth(5).unwrap();
        td.split("data-v=\"").nth(1).map(|v| (v.split('"').next().unwrap().parse::<f64>().unwrap() * 1e6).round() / 1e6)
    }

    fn overview_rows(runs: &[RunResult]) -> Vec<(String, f64, String)> {
        overview_rows_with(runs, None)
    }

    /// The overview's rows in page order: target, the main column's sort value, the row's HTML.
    fn overview_rows_with(runs: &[RunResult], planned_repeats: Option<u32>) -> Vec<(String, f64, String)> {
        let page = render_page(runs, "test", planned_repeats);
        let table = page.split("data-key=\"overview\"").nth(1).unwrap().split("</table>").next().unwrap();
        let rows: Vec<(String, f64, String)> = table
            .split("<tr")
            .skip(2)
            .map(|tr| {
                let target = tr.split("data-s=\"").nth(1).unwrap().split('"').next().unwrap().to_string();
                let main = tr.split("<td class=\"main ").nth(1).unwrap().split("</td>").next().unwrap();
                let key = main.split("data-v=\"").nth(1).map_or(f64::NEG_INFINITY, |v| v.split('"').next().unwrap().parse().unwrap());
                (target, key, tr.to_string())
            })
            .collect();
        // The page script re-sorts by the main column's value, so the page order must follow it.
        assert!(rows.windows(2).all(|w| w[0].1 >= w[1].1), "the page order follows the main column: {:?}", rows.iter().map(|r| (&r.0, r.1)).collect::<Vec<_>>());
        rows
    }

    fn order(runs: &[RunResult]) -> Vec<String> {
        overview_rows(runs).into_iter().map(|r| r.0).collect()
    }

    #[test]
    fn a_target_that_passes_fewer_apps_never_ranks_above_one_that_passes_more() {
        let mut runs = Vec::new();
        for app in ["a1", "a2", "a3"] {
            runs.push(run(app, "all-apps", 1, 90.0, true));
            runs.push(run(app, "one-app", 1, 100.0, app == "a1"));
        }
        assert_eq!(order(&runs), vec!["all-apps", "one-app"], "1 of 3 apps at full speed must not beat 3 of 3 at 90 %");
    }

    #[test]
    fn an_app_a_target_was_not_run_on_does_not_count_as_passed() {
        let mut runs = vec![run("a1", "one-app", 1, 100.0, true)];
        for app in ["a1", "a2", "a3"] {
            runs.push(run(app, "all-apps", 1, 90.0, true));
        }
        assert_eq!(order(&runs), vec!["all-apps", "one-app"]);
    }

    #[test]
    fn a_flaky_app_shows_its_passing_repeats_and_does_not_count_as_passed() {
        let mut runs = repeats("a1", "flaky", 500.0, [true, false, false]);
        runs.extend(repeats("a2", "flaky", 500.0, [true, true, true]));
        runs.extend(repeats("a1", "steady", 100.0, [true, true, true]));
        runs.extend(repeats("a2", "steady", 100.0, [true, true, true]));
        runs.extend(repeats("a1", "broken", 100.0, [false, false, false]));
        let rows = overview_rows(&runs);
        assert_eq!(rows.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(), vec!["steady", "flaky", "broken"]);
        assert!(rows[0].2.contains("3/3") && !rows[0].2.contains("1/3"), "steady: {}", rows[0].2);
        assert!(rows[1].2.contains("1/3") && rows[1].2.contains("3/3"), "flaky: {}", rows[1].2);
        assert!(rows[2].2.contains("FAIL") && rows[2].2.contains("0/3"), "broken: {}", rows[2].2);
    }

    #[test]
    fn a_flaky_app_is_no_reference_for_the_score() {
        let mut runs = repeats("a1", "flaky", 500.0, [true, false, false]);
        runs.extend(repeats("a1", "steady", 100.0, [true, true, true]));
        let rows = overview_rows(&runs);
        assert!(rows[0].0 == "steady" && rows[0].2.contains(">100<"), "the only target that passed the app scores 100: {}", rows[0].2);
    }

    #[test]
    fn with_the_same_apps_passed_the_faster_target_ranks_first() {
        let mut runs = Vec::new();
        for app in ["a1", "a2"] {
            runs.push(run(app, "fast", 1, 200.0, true));
            runs.push(run(app, "slow", 1, 100.0, true));
        }
        assert_eq!(order(&runs), vec!["fast", "slow"]);
    }

    #[test]
    fn read_p95_under_load_covers_the_same_apps_for_every_target() {
        let mut runs = Vec::new();
        for t in ["all-apps", "fails-slow-app"] {
            runs.push(loaded("quick", t, 1, 10.0, true));
            runs.push(loaded("slow", t, 1, 1000.0, t == "all-apps"));
        }
        let rows = overview_rows(&runs);
        assert_eq!(load_col(&rows, "all-apps"), Some(10.0), "the app the other target failed is left out for this one too");
        assert_eq!(load_col(&rows, "fails-slow-app"), Some(10.0), "failing the slow app must not make a target look faster");
        assert!(render_page(&runs, "test", None).contains("Here: quick (1 of 2 apps)."), "the page names the common apps");
    }

    #[test]
    fn read_p95_under_load_leaves_out_an_app_the_target_passed_only_in_some_repeats() {
        let mut runs = Vec::new();
        for (i, pass) in [true, false, false].iter().enumerate() {
            let rep = i as u32 + 1;
            runs.push(loaded("a1", "steady", rep, 100.0, true));
            runs.push(loaded("a1", "flaky", rep, 100.0, true));
            runs.push(loaded("a2", "steady", rep, 1.0, true));
            runs.push(loaded("a2", "flaky", rep, 1.0, *pass));
        }
        let rows = overview_rows(&runs);
        assert_eq!(load_col(&rows, "flaky"), Some(100.0), "an app the target did not pass adds nothing to its value");
        assert_eq!(load_col(&rows, "steady"), Some(100.0));
    }

    #[test]
    fn read_p95_under_load_is_empty_without_an_app_every_ranked_target_passed() {
        let runs = vec![loaded("a1", "only-a1", 1, 5.0, true), loaded("a2", "only-a2", 1, 500.0, true)];
        let rows = overview_rows(&runs);
        assert_eq!((load_col(&rows, "only-a1"), load_col(&rows, "only-a2")), (None, None), "5 ms on one app and 500 ms on another are not comparable");
        assert!(render_page(&runs, "test", None).contains("Here no app with a mixed phase was passed by every ranked target"));
    }

    #[test]
    fn a_target_that_passed_no_app_neither_narrows_the_common_apps_nor_gets_a_value() {
        let mut runs = Vec::new();
        for app in ["a1", "a2"] {
            runs.push(loaded(app, "x", 1, 10.0, true));
            runs.push(loaded(app, "y", 1, 40.0, true));
            runs.push(loaded(app, "dead", 1, 1.0, false));
        }
        let rows = overview_rows(&runs);
        assert_eq!((load_col(&rows, "x"), load_col(&rows, "y"), load_col(&rows, "dead")), (Some(10.0), Some(40.0), None));
    }

    #[test]
    fn an_interrupted_app_shows_passed_of_planned_and_does_not_count_as_passed() {
        let mut runs = planned(repeats("a1", "full", 100.0, [true, true, true]), 3);
        runs.extend(planned(vec![run("a1", "cut", 1, 500.0, true), run("a1", "cut", 2, 500.0, true)], 3));
        let rows = overview_rows(&runs);
        assert_eq!(rows.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(), vec!["full", "cut"], "2 of 3 planned repeats is no pass, however fast");
        assert!(rows[0].2.contains("1/1") && rows[0].2.contains("3/3"), "full: {}", rows[0].2);
        assert!(rows[1].2.contains("0/1") && rows[1].2.contains("2/3") && !rows[1].2.contains("2/2"), "cut: {}", rows[1].2);
        assert!(rows[1].2.contains("1 of 3 planned repeats not run"), "the cell says why: {}", rows[1].2);
        assert!(rows[0].2.contains(">100<"), "the unfinished target is no reference for the score: {}", rows[0].2);
        assert!(render_page(&runs, "test", None).contains("Incomplete result set: 1 planned repeats have no result"));
    }

    #[test]
    fn a_planned_repeat_that_never_started_counts_as_missing() {
        let runs = planned(vec![run("a1", "gap", 1, 100.0, true), run("a1", "gap", 3, 100.0, true)], 3);
        let row = Row { target: "gap", runs: runs.iter().collect() };
        assert_eq!((row.reps(), row.passed()), ((2, 3), false));
    }

    #[test]
    fn a_complete_set_passes_and_merged_sets_never_show_more_passed_than_planned() {
        let full = planned(repeats("a1", "t", 100.0, [true, true, true]), 3);
        let row = Row { target: "t", runs: full.iter().collect() };
        assert_eq!((row.reps(), row.passed()), ((3, 3), true));
        let merged: Vec<RunResult> = full.iter().cloned().chain(planned(vec![run("a1", "t", 1, 100.0, true)], 1)).collect();
        assert_eq!(Row { target: "t", runs: merged.iter().collect() }.reps(), (4, 4));
    }

    #[test]
    fn results_without_a_recorded_plan_say_so_and_take_the_plan_given_at_render_time() {
        let runs = vec![run("a1", "old", 1, 100.0, true), run("a1", "old", 2, 100.0, true)];
        let rows = overview_rows(&runs);
        assert!(rows[0].2.contains("2/2") && rows[0].2.contains("1/1"), "no plan known: {}", rows[0].2);
        assert!(render_page(&runs, "test", None).contains("2 runs were recorded before each result stored its planned repeats"));
        let rows = overview_rows_with(&runs, Some(3));
        assert!(rows[0].2.contains("2/3") && rows[0].2.contains("0/1"), "plan given: {}", rows[0].2);
        let stored = planned(runs, 2);
        assert!(overview_rows_with(&stored, Some(3))[0].2.contains("2/2"), "a stored plan is never overridden");
    }

    #[test]
    fn a_result_file_older_than_the_plan_field_still_loads() {
        let mut v = serde_json::to_value(run("a1", "t", 1, 100.0, true)).unwrap();
        assert_eq!(v["repeats_planned"], 0);
        v.as_object_mut().unwrap().remove("repeats_planned");
        assert_eq!(serde_json::from_value::<RunResult>(v).unwrap().repeats_planned, 0);
    }
}
