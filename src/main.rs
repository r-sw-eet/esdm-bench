mod apps;
mod client;
mod conform;
mod config;
mod data;
mod driver;
mod machine;
mod mock;
mod prng;
mod report;
mod stack;
mod stats;
mod verify;
mod workload;

use anyhow::{bail, Context, Result};
use clap::{Args, Parser, Subcommand, ValueEnum};
use config::{pick_list, Config};
use driver::{RunOpts, RunResult};
use stack::Source;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Parser)]
#[command(name = "esdm-bench", about = "Speed benchmark for the ESDM generator family")]
struct Cli {
    /// The bench repo (holds bench.yaml and data/).
    #[arg(long, global = true, default_value = ".")]
    root: PathBuf,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Args, Clone)]
struct WorkloadArgs {
    /// Size factor: 1.0 is the default product-size workload.
    #[arg(long, default_value_t = 1.0)]
    scale: f64,
    #[arg(long, default_value_t = 1)]
    seed: u64,
}

#[derive(Args, Clone)]
struct RunArgs {
    #[command(flatten)]
    workload: WorkloadArgs,
    /// `generate` builds the app from the canonical model; `example` copies the repo's generated example.
    #[arg(long, default_value = "generate")]
    source: String,
    #[arg(long, default_value_t = 16)]
    write_concurrency: usize,
    #[arg(long, default_value_t = 16)]
    read_concurrency: usize,
    /// Mixed phase: reads/writes in percent, e.g. 90/10 (0/0 skips the phase).
    #[arg(long, default_value = "90/10")]
    mix: String,
    /// Mixed phase: requests in flight, reads and writes together.
    #[arg(long, default_value_t = 16)]
    mixed_concurrency: usize,
    /// Mixed phase operations (default: max(200, 3000 x scale)).
    #[arg(long)]
    mixed_ops: Option<u64>,
    /// Run even when the resource check does not say GO; the run is marked noisy.
    #[arg(long)]
    allow_noisy: bool,
    /// Leave the stack running after the run.
    #[arg(long)]
    keep: bool,
    /// Share of first outbound calls the mock answers with 500 (exercises retries).
    #[arg(long, default_value_t = 0.0)]
    mock_fail_first: f64,
    #[arg(long, default_value_t = 300)]
    catchup_timeout_s: u64,
    #[arg(long, default_value_t = 120)]
    resolve_timeout_s: u64,
    #[arg(long, default_value_t = 300)]
    boot_timeout_s: u64,
    /// Results go to data/results/<label>/ (default: a timestamp).
    #[arg(long)]
    label: Option<String>,
    /// API port instead of bench.yaml's; the stack dir and compose project get a `p<port>` prefix.
    #[arg(long)]
    port: Option<u16>,
    /// Outbound mock port instead of bench.yaml's.
    #[arg(long)]
    mock_port: Option<u16>,
    /// Names the stack dir and compose project (`<prefix>-<app>-<target>`) instead of the port.
    #[arg(long)]
    stack_prefix: Option<String>,
    /// Keep the data of the stores in memory (folders of /dev/shm) instead of on the disk. They survive a restart of a
    /// store and go with the stack. The speeds of such a run do not compare with others, and the result says so.
    #[arg(long)]
    stores_in_memory: bool,
}

impl RunArgs {
    fn apply(&self, cfg: &mut Config) {
        stack::keep_stores_in_memory(self.stores_in_memory);
        cfg.ports.api = self.port.unwrap_or(cfg.ports.api);
        cfg.ports.mock = self.mock_port.unwrap_or(cfg.ports.mock);
    }
}

#[derive(Subcommand)]
enum Cmd {
    /// Write the workload files of one app (or `all`).
    Gen {
        #[arg(long, default_value = "all")]
        app: String,
        #[command(flatten)]
        workload: WorkloadArgs,
    },
    /// One timed run of one app on one target. Exit code 0 when every check passes, 1 on a failed check,
    /// 2 when the stack could not be built or booted.
    Run {
        #[arg(long)]
        app: String,
        #[arg(long)]
        target: String,
        #[command(flatten)]
        run: RunArgs,
    },
    /// apps x targets x repeats, one stack at a time, then the report. The exit code is the worst of its runs.
    Matrix {
        #[arg(long, default_value = "all")]
        apps: String,
        #[arg(long, default_value = "all")]
        targets: String,
        #[arg(long, default_value_t = 3)]
        repeats: u32,
        /// A results label (e.g. the smoke run): an app x target that failed there is recorded
        /// as FAIL with that reason and not timed.
        #[arg(long)]
        skip_failed_from: Option<String>,
        /// Skip runs whose result file already exists (continue an interrupted matrix).
        #[arg(long)]
        resume: bool,
        /// app-major: all repeats of one pair in a row; repeat-major: repeat 1 of every pair
        /// first, so a first full picture comes early.
        #[arg(long, value_enum, default_value_t = Order::AppMajor)]
        order: Order,
        #[command(flatten)]
        run: RunArgs,
    },
    /// Render the HTML report from results (default: the newest results folder).
    Report {
        /// A folder name under data/results, or `all`.
        #[arg(long)]
        results: Option<String>,
        /// The planned repeats per app and target, for results recorded before each run stored its plan.
        #[arg(long)]
        planned_repeats: Option<u32>,
    },
    /// Print the machine context and the resource-check verdict.
    Machine,
    /// List apps and targets from bench.yaml.
    Targets,
    /// Level 2 load conformance: concurrent writers, search narrowing, read-model indexes, the
    /// runtime contract (1002) and odd inputs on one target, per app. Exit code 0 when every check passes, 1 on a failed check, 2
    /// when a stack could not be built or booted.
    Conform {
        #[arg(long)]
        target: String,
        /// Comma list of apps, or `all` (todo, directory, search, library, external-systems; with `contract` or ids of the
        /// catalog every app they run on). Default: directory, library, search and external-systems, or the apps of the chosen ids.
        #[arg(long)]
        app: Option<String>,
        /// Comma list of checks: concurrency, narrowing (with read-model indexes), duplicate-create,
        /// lost-race, health, restart, odd-inputs. `contract` adds the family contract checks
        /// (health-shape, role-split, exactly-once, halt-counting, halt-health, halt-event, cursor-replay, crash-count, reaction-refusal, pm-outbox,
        /// self-restart, store-restart, search-recheck, facets, readiness, feed-outage, config-errors,
        /// halt-durable, pm-repair, foreign-events, page-total, stall-bound, halt-list-cap,
        /// pm-timer-without-position, pm-send-halts-instance-only, feed-transport-cut, pm-concurrent-steps), which also run by name,
        /// and every black-box id of the family test catalog. `catalog` means only those ids; each runs by its id.
        #[arg(long)]
        checks: Option<String>,
        /// Only the catalog ids of these proposals (0007, 1002, ...); may be repeated.
        #[arg(long, value_delimiter = ',')]
        proposal: Vec<String>,
        /// The tiers of the catalog to run: core, full; may be repeated. A full test not asked for is skipped.
        #[arg(long, value_delimiter = ',', default_value = "core")]
        tier: Vec<String>,
        #[arg(long, default_value_t = 18170)]
        port: u16,
        #[arg(long, default_value_t = 18179)]
        mock_port: u16,
        /// Seed rows for the narrowing check: at least this many,
        #[arg(long, default_value_t = 1000)]
        min_rows: usize,
        /// at most this many,
        #[arg(long, default_value_t = 5000)]
        max_rows: usize,
        /// and no more once this many seconds have passed and the minimum is in.
        #[arg(long, default_value_t = 40)]
        seed_budget_s: u64,
        #[arg(long, default_value = "generate")]
        source: String,
        #[arg(long)]
        keep: bool,
        #[arg(long, default_value_t = 600)]
        boot_timeout_s: u64,
        /// Reports go to data/results/<label>/ (default: conform-<timestamp>).
        #[arg(long)]
        label: Option<String>,
        /// Names the stack dir and compose project (`<prefix>-<app>-<target>`), so two conform
        /// runs of one app and target on different ports never share a stack.
        #[arg(long, default_value = "conform")]
        stack_prefix: String,
        /// Keep the data of the stores in memory (folders of /dev/shm) instead of on the disk. They survive a restart of a
        /// store and go with the stack. The speeds of such a run do not compare with others, and the result says so.
        #[arg(long)]
        stores_in_memory: bool,
    },
    /// Generate one app for one target into its stack dir and print the compose path (no build, no boot).
    Prepare {
        #[arg(long)]
        app: String,
        #[arg(long)]
        target: String,
    },
}

fn opts(app: &str, target: &str, repeat: u32, repeats_planned: u32, r: &RunArgs) -> Result<RunOpts> {
    Ok(RunOpts {
        app: app.into(),
        target: target.into(),
        repeat,
        repeats_planned,
        source: match r.source.as_str() {
            "generate" => Source::Generate,
            "example" => Source::Example,
            other => bail!("--source is generate or example, not {other}"),
        },
        write_concurrency: r.write_concurrency.max(1),
        read_concurrency: r.read_concurrency.max(1),
        allow_noisy: r.allow_noisy,
        keep: r.keep,
        mock_fail_first: r.mock_fail_first,
        mix_read_pct: parse_mix(&r.mix)?,
        mixed_concurrency: r.mixed_concurrency.max(1),
        mixed_ops: r.mixed_ops,
        catchup_timeout: Duration::from_secs(r.catchup_timeout_s),
        resolve_timeout: Duration::from_secs(r.resolve_timeout_s),
        boot_timeout: Duration::from_secs(r.boot_timeout_s),
        stack_prefix: r.stack_prefix.clone().or(r.port.map(|p| format!("p{p}"))),
    })
}

/// `90/10` -> 90 (percent reads); the two parts must add up to 100, or be 0/0 for no mixed phase.
fn parse_mix(s: &str) -> Result<u32> {
    let (r, w) = s.split_once('/').ok_or_else(|| anyhow::anyhow!("--mix is reads/writes, e.g. 90/10"))?;
    let (r, w): (u32, u32) = (r.trim().parse()?, w.trim().parse()?);
    match (r, w) {
        (0, 0) => Ok(0),
        _ if r + w == 100 => Ok(r),
        _ => bail!("--mix {s}: the parts must add up to 100"),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, ValueEnum)]
enum Order {
    AppMajor,
    RepeatMajor,
}

/// The (app, target, repeat) runs of a matrix in the order they run.
fn plan(apps: &[String], targets: &[String], repeats: u32, order: Order) -> Vec<(String, String, u32)> {
    let mut out = Vec::new();
    match order {
        Order::AppMajor => {
            for a in apps {
                for t in targets {
                    for r in 1..=repeats {
                        out.push((a.clone(), t.clone(), r));
                    }
                }
            }
        }
        Order::RepeatMajor => {
            for r in 1..=repeats {
                for a in apps {
                    for t in targets {
                        out.push((a.clone(), t.clone(), r));
                    }
                }
            }
        }
    }
    out
}

fn workload_for(cfg: &Config, app: &str, w: &WorkloadArgs) -> Result<workload::Workload> {
    let dir = workload::dir_for(&cfg.data().join("workloads"), app, w.scale, w.seed);
    if let Ok(existing) = workload::load(&dir) {
        return Ok(existing);
    }
    let wl = apps::generate(app, w.scale, w.seed)?;
    workload::save(&wl, &dir)?;
    Ok(wl)
}

fn results_dir(cfg: &Config, label: &Option<String>) -> PathBuf {
    let name = label.clone().unwrap_or_else(|| chrono::Local::now().format("%Y-%m-%dT%H-%M-%S").to_string());
    cfg.data().join("results").join(name)
}

fn save_result(dir: &Path, r: &RunResult) -> Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let p = dir.join(format!("{}__{}__r{}.json", r.app, r.target, r.repeat));
    std::fs::write(&p, serde_json::to_vec_pretty(r)?)?;
    Ok(p)
}

fn load_results(dir: &Path) -> Result<Vec<RunResult>> {
    let mut out = Vec::new();
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)?.filter_map(|e| e.ok()).map(|e| e.path()).collect();
    files.sort();
    for p in files {
        let name = p.file_name().unwrap().to_string_lossy().to_string();
        if p.is_dir() {
            out.extend(load_results(&p)?);
        } else if name.ends_with(".json") && name.contains("__") {
            out.push(serde_json::from_slice(&std::fs::read(&p)?).with_context(|| p.display().to_string())?);
        }
    }
    Ok(out)
}

fn write_summary(dir: &Path, runs: &[RunResult]) -> Result<()> {
    let rows: Vec<serde_json::Value> = runs
        .iter()
        .map(|r| {
            serde_json::json!({
                "app": r.app, "target": r.target, "repeat": r.repeat, "repeats_planned": r.repeats_planned, "noisy": r.noisy, "stores_in_memory": r.stores_in_memory, "power": r.machine_before.power, "power_warnings": r.power_warnings, "verify_pass": r.verify_pass, "error": r.error,
                "build_s": r.build_s, "boot_s": r.boot_s, "write_per_s": r.write.per_s, "write_p95_ms": r.write.latency.p95_ms,
                "unexpected": r.write.unexpected + r.write.errors + r.write.unanswered + r.write.await_timeouts, "catchup_s": r.catchup_s,
                "drain_s": r.drain.as_ref().and_then(|d| d.drain_s), "projection_per_s": r.drain.as_ref().and_then(|d| d.projection_per_s),
                "read_per_s": r.read.per_s, "read_p95_ms": r.read.latency.p95_ms,
                "mixed_read_p95_ms": r.mixed.as_ref().map(|m| m.read_latency.p95_ms), "mixed_write_per_s": r.mixed.as_ref().map(|m| m.write_per_s),
                "freshness_p95_ms": r.mixed.as_ref().filter(|m| m.freshness.observed > 0).map(|m| m.freshness.lag.p95_ms),
            })
        })
        .collect();
    std::fs::write(dir.join("summary.json"), serde_json::to_vec_pretty(&rows)?)?;
    Ok(())
}

fn write_report(cfg: &Config, runs: &[RunResult], label: &str, planned_repeats: Option<u32>) -> Result<PathBuf> {
    let dir = cfg.data().join("artifacts").join("artifact-001-bench-report");
    std::fs::create_dir_all(&dir)?;
    let page = dir.join("index.html");
    std::fs::write(&page, report::render(runs, label, planned_repeats))?;
    let index = cfg.data().join("artifacts").join("_index.md");
    let today = chrono::Local::now().format("%Y-%m-%d");
    let text = format!(
        "# Artifacts\n\nLocal pages of this repo, newest first. Never published.\n\n| Folder | Title | Contents | Updated |\n|---|---|---|---|\n| [artifact-001-bench-report](artifact-001-bench-report/index.html) | ESDM Bench Report | Benchmark results per app and target: phases, latencies, catch-up, correctness, machine context ({label}) | {today} |\n"
    );
    std::fs::write(index, text)?;
    Ok(page)
}

fn newest_results(cfg: &Config) -> Result<PathBuf> {
    let base = cfg.data().join("results");
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(&base).with_context(|| format!("no results in {}", base.display()))?.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.is_dir()).collect();
    dirs.sort_by_key(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok());
    dirs.pop().context("no results folder yet")
}

/// Names what went wrong and ends the process with the code of the run.
fn end(code: i32, wrong: &[String]) -> ! {
    for w in wrong {
        println!("failed: {}", w.chars().take(400).collect::<String>());
    }
    println!("exit code {code}");
    std::process::exit(code)
}

#[tokio::main]
async fn main() -> Result<()> {
    tokio::spawn(async {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
        tokio::task::spawn_blocking(stack::down_all).await.ok();
        std::process::exit(130);
    });
    let cli = Cli::parse();
    let root = std::fs::canonicalize(&cli.root)?;
    let mut cfg = Config::load(&root)?;
    match cli.cmd {
        Cmd::Gen { app, workload: w } => {
            for a in pick_list(&app, apps::APPS.iter().map(|s| s.to_string())) {
                let dir = workload::dir_for(&cfg.data().join("workloads"), &a, w.scale, w.seed);
                let wl = apps::generate(&a, w.scale, w.seed)?;
                workload::save(&wl, &dir)?;
                println!("{a}: {} commands ({} refusals expected), {} queries, {} checks -> {}", wl.meta.commands, wl.meta.expected_refusals, wl.meta.queries, wl.checks.len(), dir.display());
            }
        }
        Cmd::Run { app, target, run } => {
            run.apply(&mut cfg);
            let wl = workload_for(&cfg, &app, &run.workload)?;
            let dir = results_dir(&cfg, &run.label);
            let o = opts(&app, &target, 1, 1, &run)?;
            let r = match driver::run(&cfg, &wl, &o).await {
                Ok(r) => r,
                Err(e) => {
                    println!("not started: {e:#}\nexit code 2");
                    std::process::exit(2);
                }
            };
            let p = save_result(&dir, &r)?;
            println!("result: {}{}", p.display(), r.error.as_ref().map(|e| format!("\nerror: {e}")).unwrap_or_default());
            let runs = load_results(&dir)?;
            write_summary(&dir, &runs)?;
            println!("report: {}", write_report(&cfg, &runs, &dir.file_name().unwrap().to_string_lossy(), None)?.display());
            end(r.exit_code(), &r.failures());
        }
        Cmd::Matrix { apps: a, targets: t, repeats, skip_failed_from, resume, order, run } => {
            run.apply(&mut cfg);
            let app_list = pick_list(&a, cfg.apps.iter().filter(|(_, v)| !v.conform_only).map(|(k, _)| k.clone()));
            let target_list = pick_list(&t, cfg.targets.keys().cloned());
            let dir = results_dir(&cfg, &run.label);
            let failed_before: std::collections::BTreeMap<(String, String), String> = match &skip_failed_from {
                Some(l) => load_results(&cfg.data().join("results").join(l))?
                    .into_iter()
                    .filter(|r| !r.verify_pass || r.error.is_some())
                    .map(|r| {
                        let why = r.error.clone().or_else(|| r.verify.iter().find(|c| !c.pass).map(|c| format!("{}: {}", c.name, c.detail))).unwrap_or_default();
                        ((r.app.clone(), r.target.clone()), why.chars().take(300).collect())
                    })
                    .collect(),
                None => std::collections::BTreeMap::new(),
            };
            let runs_planned = plan(&app_list, &target_list, repeats, order);
            let total = runs_planned.len();
            let label = dir.file_name().unwrap().to_string_lossy().to_string();
            let mut code = 0;
            let mut workloads: std::collections::BTreeMap<String, workload::Workload> = std::collections::BTreeMap::new();
            for (n, (app, target, rep)) in runs_planned.iter().enumerate() {
                let n = n + 1;
                if !workloads.contains_key(app) {
                    workloads.insert(app.clone(), workload_for(&cfg, app, &run.workload)?);
                }
                let wl = &workloads[app];
                if failed_before.contains_key(&(app.clone(), target.clone())) {
                    code = code.max(1);
                }
                if let Some(why) = failed_before.get(&(app.clone(), target.clone())) {
                    if *rep == 1 {
                        let r = driver::RunResult { app: app.clone(), target: target.clone(), repeat: 1, repeats_planned: repeats, workload: wl.meta.clone(), notes: cfg.notes_for(app, target), error: Some(format!("not timed: the {} run failed: {why}", skip_failed_from.as_deref().unwrap_or(""))), ..Default::default() };
                        let p = save_result(&dir, &r)?;
                        println!("== run {n}/{total}: skip {app} on {target}: failed in {}\n   FAILED {}", skip_failed_from.as_deref().unwrap_or(""), p.display());
                    } else {
                        println!("== run {n}/{total}: skip {app} on {target}, repeat {rep}: failed before");
                    }
                    continue;
                }
                let kept = dir.join(format!("{app}__{target}__r{rep}.json"));
                if resume && kept.is_file() {
                    code = code.max(serde_json::from_slice::<RunResult>(&std::fs::read(&kept)?)?.exit_code());
                    println!("== run {n}/{total}: {app} on {target}, repeat {rep}: done before, kept");
                    continue;
                }
                println!("== run {n}/{total}: {app} on {target}, repeat {rep}");
                match driver::run(&cfg, wl, &opts(app, target, *rep, repeats, &run)?).await {
                    Ok(r) => {
                        let p = save_result(&dir, &r)?;
                        let wrong = r.failures();
                        code = code.max(r.exit_code());
                        println!("   {} {}", if wrong.is_empty() { "ok" } else { "FAILED" }, p.display());
                        for w in &wrong {
                            println!("   {}", w.chars().take(400).collect::<String>());
                        }
                    }
                    Err(e) => {
                        code = 2;
                        println!("   not started: {e:#}");
                    }
                }
                let runs = load_results(&dir).unwrap_or_default();
                write_summary(&dir, &runs)?;
                write_report(&cfg, &runs, &label, None)?;
            }
            let runs = load_results(&dir)?;
            println!("summary: {}", dir.join("summary.json").display());
            println!("report: {}", write_report(&cfg, &runs, &dir.file_name().unwrap().to_string_lossy(), None)?.display());
            end(code, &[]);
        }
        Cmd::Report { results, planned_repeats } => {
            let (runs, label) = match results.as_deref() {
                Some("all") => (load_results(&cfg.data().join("results"))?, "all results".to_string()),
                Some(name) => (load_results(&cfg.data().join("results").join(name))?, name.to_string()),
                None => {
                    let d = newest_results(&cfg)?;
                    (load_results(&d)?, d.file_name().unwrap().to_string_lossy().to_string())
                }
            };
            println!("{}", write_report(&cfg, &runs, &label, planned_repeats)?.display());
        }
        Cmd::Conform { target, app, checks, proposal, tier, port, mock_port, min_rows, max_rows, seed_budget_s, source, keep, boot_timeout_s, label, stack_prefix, stores_in_memory } => {
            stack::keep_stores_in_memory(stores_in_memory);
            let named = checks.as_deref().is_some_and(|c| c != "all");
            let checks = checks.unwrap_or(if proposal.is_empty() { "all" } else { "catalog" }.into());
            let checks: Vec<String> = pick_list(&checks, conform::CHECKS.iter().map(|s| s.to_string()));
            let known = |c: &str| conform::CHECKS.contains(&c) || conform::CONTRACT.contains(&c) || conform::GROUPS.contains(&c) || conform::catalog_ids().any(|i| i == c);
            if let Some(bad) = checks.iter().find(|c| !known(c)) {
                bail!("unknown check `{bad}` (known: {}, {}, {}, and the ids of blueprint/tests.json)", conform::CHECKS.join(", "), conform::GROUPS.join(", "), conform::CONTRACT.join(", "));
            }
            if let Some(bad) = tier.iter().find(|t| !["core", "full"].contains(&t.as_str())) {
                bail!("--tier is core or full, not {bad}");
            }
            let selection = conform::Selection::load(&cfg, &proposal, &tier)?;
            let listed = selection.apps(&checks);
            let app_list = match &app {
                Some(a) => pick_list(a, if listed.is_empty() { conform::ALL_APPS.iter().map(|s| s.to_string()).collect::<Vec<_>>() } else { listed }.into_iter()),
                None if listed.is_empty() => conform::DEFAULT_APPS.iter().map(|s| s.to_string()).collect(),
                None => listed,
            };
            let source = match source.as_str() {
                "generate" => Source::Generate,
                "example" => Source::Example,
                other => bail!("--source is generate or example, not {other}"),
            };
            let label = label.unwrap_or_else(|| format!("conform-{}", chrono::Local::now().format("%Y-%m-%dT%H-%M-%S")));
            let dir = cfg.data().join("results").join(&label);
            std::fs::create_dir_all(&dir)?;
            let mut reports = Vec::new();
            for a in app_list {
                println!("== conform {a} on {target}");
                let o = conform::Opts { app: a.clone(), target: target.clone(), api_port: port, mock_port, keep, source, checks: checks.clone(), selection: selection.clone(), min_rows, max_rows, seed_budget: Duration::from_secs(seed_budget_s), boot_timeout: Duration::from_secs(boot_timeout_s), prefix: stack_prefix.clone() };
                let r = match conform::run(&cfg, &o).await {
                    Ok(r) => r,
                    Err(e) => conform::Report { app: a.clone(), target: target.clone(), error: Some(format!("{e:#}")), ..Default::default() },
                };
                std::fs::write(dir.join(format!("conform__{a}__{target}.json")), serde_json::to_vec_pretty(&r)?)?;
                if let Some(e) = &r.error {
                    println!("   ERROR {}", e.lines().take(6).collect::<Vec<_>>().join("\n         "));
                }
                reports.push(r);
            }
            println!("\nlevel 2 on {target} (reports in {}){}:", dir.display(), if stores_in_memory { ", stores in memory" } else { "" });
            println!("  {:10} {:20} {:7} {:>8}  failed checks", "app", "check", "result", "secs");
            for r in &reports {
                if r.error.is_some() {
                    println!("  {:10} {:20} {:7} {:>8.1}", r.app, "(stack)", "ERROR", r.total_s);
                }
                for c in &r.checks {
                    println!("  {:10} {:20} {:7} {:>8.1}  {}", r.app, c.name, c.status, c.secs, if c.status == "FAIL" { c.detail.first().cloned().unwrap_or_default().chars().take(140).collect::<String>() } else { String::new() });
                }
                println!("  {:10} {:20} {:7} {:>8.1}  (build {:.0} s, boot {:.0} s, processes {})", r.app, "= total", r.verdict(), r.total_s, r.build_s, r.boot_s, r.process_shape);
            }
            let tally = conform::Tally::of(&reports, if named || !proposal.is_empty() { &checks } else { &[] });
            println!("\nper check: {} pass, {} fail, {} skip of {}; per check run: {} pass, {} fail, {} skip", tally.passed.len(), tally.failed.len(), tally.skipped.len(), tally.passed.len() + tally.failed.len() + tally.skipped.len(), tally.runs[0], tally.runs[1], tally.runs[2]);
            for (name, why) in &tally.skipped {
                println!("  skipped {name}: {why}");
            }
            if !tally.unrun.is_empty() {
                println!("  selected but not run: {}", tally.unrun.join(", "));
            }
            let uncovered = selection.without_check();
            if checks.iter().any(|c| conform::GROUPS.contains(&c.as_str())) && !uncovered.is_empty() {
                println!("  in the catalog, but without a check in this bench: {}", uncovered.join(", "));
            }
            let code = tally.exit_code();
            println!("exit code {code}");
            std::process::exit(code);
        }
        Cmd::Machine => println!("{}", serde_json::to_string_pretty(&machine::snapshot())?),
        Cmd::Prepare { app, target } => {
            let st = stack::prepare(&cfg, &app, &target, Source::Generate)?;
            println!("{}", st.compose_dir.join("compose.yaml").display());
        }
        Cmd::Targets => {
            println!("apps:");
            for (k, v) in &cfg.apps {
                let model = cfg.workspace().join(&v.model);
                println!("  {k:18} {}{}", v.model, if model.is_dir() { "" } else { "  (model missing)" });
            }
            println!("targets:");
            for (k, v) in &cfg.targets {
                println!("  {k:18} {} via {}", v.generator, v.repo);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeat_major_runs_every_pair_once_before_any_second_repeat() {
        let apps = vec!["a".to_string(), "b".to_string()];
        let targets = vec!["x".to_string(), "y".to_string()];
        let p = plan(&apps, &targets, 3, Order::RepeatMajor);
        assert_eq!(p.len(), 12);
        assert!(p[..4].iter().all(|r| r.2 == 1) && p[4..8].iter().all(|r| r.2 == 2) && p[8..].iter().all(|r| r.2 == 3));
        assert_eq!(p[1], ("a".to_string(), "y".to_string(), 1));
        assert_eq!(p[2], ("b".to_string(), "x".to_string(), 1));
    }

    #[test]
    fn a_run_records_the_repeats_its_matrix_planned() {
        let Cmd::Run { run, .. } = Cli::parse_from(["esdm-bench", "run", "--app", "a", "--target", "x"]).cmd else { panic!("not a run") };
        let o = opts("a", "x", 2, 3, &run).unwrap();
        assert_eq!((o.repeat, o.repeats_planned), (2, 3));
    }

    #[test]
    fn mix_parses_and_rejects_bad_shares() {
        assert_eq!(parse_mix("90/10").unwrap(), 90);
        assert_eq!(parse_mix("0/0").unwrap(), 0);
        assert!(parse_mix("90/20").is_err());
    }

    #[test]
    fn app_major_keeps_the_repeats_of_a_pair_together() {
        let apps = vec!["a".to_string()];
        let targets = vec!["x".to_string(), "y".to_string()];
        let p = plan(&apps, &targets, 2, Order::AppMajor);
        assert_eq!(p, vec![("a".into(), "x".into(), 1), ("a".into(), "x".into(), 2), ("a".into(), "y".into(), 1), ("a".into(), "y".into(), 2)]);
    }
}
