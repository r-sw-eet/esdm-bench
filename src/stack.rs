//! One target's app as a Docker Compose stack in data/stacks/<app>-<target>/: generated from the
//! canonical model (or copied from the repo's example), only the api published, on the bench port.

use crate::config::{AppCfg, Config, TargetCfg};
use anyhow::{anyhow, bail, Context, Result};
use serde_yaml::{Mapping, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

/// The readiness route of the contract, and what an app of before R9 is asked instead.
pub const READY: &str = "/health/ready";
pub const OLD_READY: &str = "/_dev/catalog";

pub struct Stack {
    pub dir: PathBuf,
    pub compose_dir: PathBuf,
    pub project: String,
    pub source: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Source {
    Generate,
    Example,
}

fn copy_tree(from: &Path, to: &Path, skip: &[&str]) -> Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from).with_context(|| format!("read {}", from.display()))? {
        let entry = entry?;
        let name = entry.file_name();
        let name_s = name.to_string_lossy();
        if skip.contains(&name_s.as_ref()) {
            continue;
        }
        let src = entry.path();
        let dst = to.join(&name);
        let ft = entry.file_type()?;
        if ft.is_dir() {
            copy_tree(&src, &dst, skip)?;
        } else if ft.is_file() {
            std::fs::copy(&src, &dst)?;
        } else if ft.is_symlink() {
            if let Ok(target) = std::fs::read_link(&src) {
                let _ = std::os::unix::fs::symlink(target, &dst);
            }
        }
    }
    Ok(())
}

const SKIP: &[&str] = &["target", "node_modules", "__pycache__", ".pytest_cache", "vendor", "var", ".gradle", "build"];

fn find_compose(dir: &Path, depth: usize) -> Option<PathBuf> {
    if dir.join("compose.yaml").is_file() {
        return Some(dir.to_path_buf());
    }
    if depth == 0 {
        return None;
    }
    let mut subdirs: Vec<PathBuf> = std::fs::read_dir(dir).ok()?.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.is_dir()).collect();
    subdirs.sort();
    subdirs.into_iter().find_map(|d| find_compose(&d, depth - 1))
}

pub fn project_name(app: &str, target: &str) -> String {
    format!("bench-{app}-{target}").replace(|c: char| !c.is_ascii_alphanumeric() && c != '-', "-")
}

/// Generates (or copies) the app into a fresh stack dir. Nothing is written into the generator repos.
pub fn prepare(cfg: &Config, app: &str, target: &str, source: Source) -> Result<Stack> {
    prepare_as(cfg, app, target, source, None)
}

/// Like `prepare`, with `prefix` naming the stack dir and compose project (so a conform run and a
/// bench run never share one).
pub fn prepare_as(cfg: &Config, app: &str, target: &str, source: Source, prefix: Option<&str>) -> Result<Stack> {
    let a: &AppCfg = cfg.app(app)?;
    let t: &TargetCfg = cfg.target(target)?;
    let ws = cfg.workspace();
    let repo = ws.join(&t.repo);
    let dir = cfg.data().join("stacks").join(match prefix {
        Some(p) => format!("{p}-{app}-{target}"),
        None => format!("{app}-{target}"),
    });
    if dir.exists() {
        std::fs::remove_dir_all(&dir)?;
    }
    std::fs::create_dir_all(&dir)?;
    let compose_dir = match source {
        Source::Generate => {
            copy_tree(&ws.join(&a.model), &dir.join("model"), &[])?;
            if let Some(w) = &a.wiring {
                copy_tree(&ws.join(w), &dir.join("external-systems"), &[])?;
            }
            if let Some(b) = &a.authoring {
                copy_tree(&ws.join(b), &dir.join("authoring"), &[])?;
            }
            let package = app.replace('-', "");
            let mut yaml = format!("target: {}\nmodel: model\nout: generated\noptions:\n  appName: {app}\n", t.generator);
            for (k, v) in &t.options {
                yaml.push_str(&format!("  {k}: {}\n", v.replace("{app_package}", &package)));
            }
            std::fs::write(dir.join("esdmgen.yaml"), yaml)?;
            let home = std::env::var("HOME").unwrap_or_default();
            let subst = |s: &str| s.replace("{home}", &home).replace("{repo}", &repo.to_string_lossy()).replace("{appdir}", &dir.to_string_lossy()).replace("{generator}", &t.generator);
            let args: Vec<String> = t.generate.iter().map(|s| subst(s)).collect();
            let mut cmd = Command::new(&args[0]);
            cmd.args(&args[1..]).current_dir(&dir);
            for (k, v) in &t.env {
                cmd.env(k, subst(v));
            }
            let out = cmd.output().with_context(|| format!("run generator {}", args[0]))?;
            std::fs::write(dir.join("generate.log"), [out.stdout.as_slice(), out.stderr.as_slice()].concat())?;
            if !out.status.success() {
                bail!("generator for {target} failed (see {}/generate.log):\n{}", dir.display(), String::from_utf8_lossy(&out.stderr).chars().take(2000).collect::<String>());
            }
            find_compose(&dir.join("generated"), 2).ok_or_else(|| anyhow!("generator wrote no compose.yaml under {}/generated", dir.display()))?
        }
        Source::Example => {
            let from = repo.join("examples").join(app).join("generated").join(&t.example);
            if !from.join("compose.yaml").is_file() {
                bail!("no generated example at {}", from.display());
            }
            let to = dir.join("generated").join(&t.example);
            copy_tree(&from, &to, SKIP)?;
            to
        }
    };
    if t.m2_overlay && compose_dir.join(".m2-overlay").is_dir() {
        let src = PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".m2/repository/com/opencqrs");
        if src.is_dir() {
            copy_tree(&src, &compose_dir.join(".m2-overlay/com/opencqrs"), &[])?;
        }
    }
    let project = match prefix {
        Some(p) => format!("{p}-{app}-{target}").replace(|c: char| !c.is_ascii_alphanumeric() && c != '-', "-"),
        None => project_name(app, target),
    };
    Ok(Stack { dir, compose_dir, project, source: format!("{source:?}").to_lowercase() })
}

/// The wiring's environment: base URLs at the bench mock, stand-in credentials, the webhook secret.
pub fn wiring_env(cfg: &Config, app: &str, mock_base: &str) -> Result<BTreeMap<String, String>> {
    let mut env = BTreeMap::new();
    let Some(w) = &cfg.app(app)?.wiring else { return Ok(env) };
    let dir = cfg.workspace().join(w);
    if !dir.is_dir() {
        bail!("the wiring of {app} is not at {}: without it the app would call the real providers", dir.display());
    }
    for (sub, inbound) in [("outbound", false), ("inbound", true)] {
        if !dir.join(sub).exists() {
            continue;
        }
        let rd = std::fs::read_dir(dir.join(sub))?;
        let mut files: Vec<PathBuf> = rd.filter_map(|e| e.ok()).map(|e| e.path()).collect();
        files.sort();
        for f in files {
            let doc: Value = serde_yaml::from_slice(&std::fs::read(&f)?)?;
            let system = doc.get("system").and_then(Value::as_str).unwrap_or("").to_string();
            if inbound {
                if let Some(routes) = doc.get("routes").and_then(Value::as_mapping) {
                    for (_, r) in routes {
                        if let Some(e) = r.get("token").and_then(|t| t.get("env")).and_then(Value::as_str) {
                            env.insert(e.to_string(), cfg.webhook_secret.clone());
                        }
                    }
                }
            } else {
                if system.is_empty() {
                    bail!("{} names no system, so its base URL cannot point at the mock", f.display());
                }
                let url = format!("{mock_base}/{system}");
                env.insert(format!("{}_BASE_URL", system.to_uppercase().replace(|c: char| !c.is_ascii_alphanumeric(), "_")), url.clone());
                if let Some(b) = doc.get("base-url").and_then(Value::as_str) {
                    if let Some(name) = b.strip_prefix("${").and_then(|s| s.strip_suffix('}')) {
                        env.insert(name.to_string(), url);
                    }
                }
                if let Some(e) = doc.get("auth").and_then(|a| a.get("env")).and_then(Value::as_str) {
                    env.insert(e.to_string(), "bench-stand-in".into());
                }
            }
        }
    }
    Ok(env)
}

/// The app's own services: built here, running the image of a built service, or given an `APP_ROLE`
/// (one image, two roles). Every other service is a store.
pub fn app_services(doc: &Value) -> Vec<String> {
    let Some(services) = doc.get("services").and_then(Value::as_mapping) else { return vec![] };
    let built_images: Vec<&str> = services.values().filter(|s| s.get("build").is_some()).filter_map(|s| s.get("image").and_then(Value::as_str)).collect();
    services
        .iter()
        .filter(|(_, s)| s.get("build").is_some() || s.get("image").and_then(Value::as_str).is_some_and(|i| built_images.contains(&i)) || role_of(s).is_some())
        .filter_map(|(k, _)| k.as_str().map(String::from))
        .collect()
}

/// The `APP_ROLE` a service's environment sets, if any.
pub fn role_of(svc: &Value) -> Option<String> {
    match svc.get("environment") {
        Some(Value::Mapping(m)) => m.get("APP_ROLE").and_then(|v| v.as_str().map(String::from)),
        Some(Value::Sequence(list)) => list.iter().filter_map(Value::as_str).find_map(|x| x.strip_prefix("APP_ROLE=").map(String::from)),
        _ => None,
    }
}

/// The process shape a stack runs, e.g. `api(api) + worker(worker)`: each app service with its role.
pub fn process_shape(stack: &Stack) -> String {
    let Ok(doc) = std::fs::read(stack.compose_dir.join("compose.bench.yaml")).map_err(anyhow::Error::from).and_then(|b| serde_yaml::from_slice::<Value>(&b).map_err(Into::into)) else {
        return String::new();
    };
    let services = doc.get("services").and_then(Value::as_mapping);
    app_services(&doc)
        .iter()
        .map(|n| match services.and_then(|m| m.get(n.as_str())).and_then(role_of) {
            Some(r) => format!("{n}({r})"),
            None => n.clone(),
        })
        .collect::<Vec<_>>()
        .join(" + ")
}

/// The app's compose file as `docker compose up` reads it, with an override file beside it when there is one.
/// Docker itself merges the two: only it knows how lists, ports and volumes come together.
pub fn read_compose(dir: &Path) -> Result<Value> {
    let overridden = ["compose.override.yaml", "compose.override.yml"].iter().any(|f| dir.join(f).is_file());
    let text = if overridden {
        let out = Command::new("docker").args(["compose", "config", "--no-interpolate", "--no-normalize", "--no-path-resolution"]).env_remove("COMPOSE_FILE").current_dir(dir).output().context("docker compose config")?;
        if !out.status.success() {
            bail!("docker compose config in {} failed:\n{}", dir.display(), tail(&String::from_utf8_lossy(&out.stderr), 20));
        }
        out.stdout
    } else {
        std::fs::read(dir.join("compose.yaml")).with_context(|| dir.join("compose.yaml").display().to_string())?
    };
    let mut doc: Value = serde_yaml::from_slice(&text)?;
    for svc in doc.get_mut("services").and_then(Value::as_mapping_mut).into_iter().flat_map(|m| m.values_mut()).filter_map(Value::as_mapping_mut) {
        if let Some(Value::Sequence(list)) = svc.get("environment") {
            let map: Mapping = list.iter().filter_map(Value::as_str).map(|s| s.split_once('=').map(|(k, v)| (k.into(), v.into())).unwrap_or((s.into(), Value::Null))).collect();
            svc.insert("environment".into(), Value::Mapping(map));
        }
    }
    Ok(doc)
}

/// The port inside the container: `8080:3100`, `3100` or the long form with `target`.
pub fn inner_port(port: &Value) -> Option<String> {
    let number = |v: &Value| v.as_str().map(String::from).or_else(|| v.as_u64().map(|n| n.to_string()));
    let p = number(port.get("target").unwrap_or(port))?;
    p.rsplit(':').next().map(String::from)
}

/// A reference with a default of its own (`${NAME:-local}`) as that default: the checks read the stores with it, and a
/// variable of the shell that runs the bench changes nothing.
fn with_default(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find("${") {
        let Some(end) = rest[at..].find('}').map(|e| at + e) else { break };
        let (name, default) = rest[at + 2..end].split_once('-').unwrap_or((&rest[at + 2..end], ""));
        let keep = default.is_empty() || default.contains('$') || name.trim_end_matches(':') == "COMPOSE_PROJECT_NAME";
        out.push_str(&rest[..at]);
        out.push_str(if keep { &rest[at..=end] } else { default });
        rest = &rest[end + 1..];
    }
    out + rest
}

fn fill_defaults(v: &mut Value) {
    match v {
        Value::String(s) => *s = with_default(s),
        Value::Sequence(l) => l.iter_mut().for_each(fill_defaults),
        Value::Mapping(m) => m.values_mut().for_each(fill_defaults),
        _ => {}
    }
}

/// `--stores-in-memory`: the named volumes of every stack of this process are folders of /dev/shm.
static STORES_IN_MEMORY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
const MEMORY: &str = "/dev/shm/esdm-bench";

pub fn keep_stores_in_memory(on: bool) {
    STORES_IN_MEMORY.store(on, std::sync::atomic::Ordering::Relaxed);
}

pub fn stores_in_memory() -> bool {
    STORES_IN_MEMORY.load(std::sync::atomic::Ordering::Relaxed)
}

fn memory_dir(project: &str) -> PathBuf {
    Path::new(MEMORY).join(project)
}

/// Folders, not tmpfs volumes: a tmpfs is empty again once the store was stopped and started.
fn volumes_in_memory(doc: &mut Value, project: &str) {
    for (name, v) in doc.get_mut("volumes").and_then(Value::as_mapping_mut).into_iter().flatten() {
        let device = memory_dir(project).join(name.as_str().unwrap_or("volume")).display().to_string();
        *v = serde_json::from_value(serde_json::json!({ "driver": "local", "driver_opts": { "type": "none", "o": "bind", "device": device } })).expect("a mapping");
    }
}

fn bench_file(dir: &Path) -> Option<Value> {
    serde_yaml::from_slice(&std::fs::read(dir.join("compose.bench.yaml")).ok()?).ok()
}

/// The folders have to be there before compose starts a store, and `down` takes them away.
pub fn make_memory_dirs(stack: &Stack) -> Result<()> {
    let Some(doc) = bench_file(&stack.compose_dir) else { return Ok(()) };
    for v in doc.get("volumes").and_then(Value::as_mapping).into_iter().flat_map(|m| m.values()) {
        if let Some(d) = v["driver_opts"]["device"].as_str().filter(|d| d.starts_with(MEMORY)) {
            std::fs::create_dir_all(d).with_context(|| format!("make {d}"))?;
        }
    }
    Ok(())
}

/// The files belong to the users of the stores, so a container of one of the stack's own images removes them.
fn remove_memory_dir(project: &str, dir: &Path) {
    let memory = memory_dir(project);
    if !memory.is_dir() || std::fs::remove_dir_all(&memory).is_ok() {
        return;
    }
    let doc = bench_file(dir).unwrap_or(Value::Null);
    let images: Vec<&str> = doc["services"].as_mapping().into_iter().flat_map(|m| m.values()).filter(|s| s.get("build").is_none()).filter_map(|s| s["image"].as_str()).collect();
    for image in images.iter().copied().filter(|i| i.contains("mongo") || i.contains("postgres")) {
        let _ = Command::new("docker").args(["run", "--rm", "--network", "none", "--user", "0", "--entrypoint", "find", "-v", &format!("{}:/gone", memory.display()), image, "/gone", "-mindepth", "1", "-delete"]).output();
        if std::fs::remove_dir_all(&memory).is_ok() {
            return;
        }
    }
    eprintln!("  {} could not be removed", memory.display());
}

/// Writes compose.bench.yaml: only `api` published (on 127.0.0.1), wiring env on every app service.
pub fn write_compose(stack: &Stack, api_port: u16, env: &BTreeMap<String, String>) -> Result<()> {
    let mut doc = read_compose(&stack.compose_dir)?;
    let own = app_services(&doc);
    let services = doc.get_mut("services").and_then(Value::as_mapping_mut).ok_or_else(|| anyhow!("compose.yaml has no services"))?;
    for (name, svc) in services.iter_mut() {
        let name = name.as_str().unwrap_or("");
        fill_defaults(svc);
        let Some(svc) = svc.as_mapping_mut() else { continue };
        if name == "api" {
            let internal = svc.get("ports").and_then(Value::as_sequence).and_then(|p| p.first()).and_then(inner_port).unwrap_or_else(|| "8080".into());
            svc.insert("ports".into(), Value::Sequence(vec![Value::String(format!("127.0.0.1:{api_port}:{internal}"))]));
        } else {
            svc.remove("ports");
        }
        if !env.is_empty() && own.iter().any(|o| o == name) {
            let mut merged = svc.get("environment").and_then(Value::as_mapping).cloned().unwrap_or_default();
            for (k, v) in env {
                merged.insert(k.clone().into(), v.clone().into());
            }
            svc.insert("environment".into(), Value::Mapping(merged));
            let mut hosts = svc.get("extra_hosts").and_then(Value::as_sequence).cloned().unwrap_or_default();
            hosts.push("host.docker.internal:host-gateway".into());
            svc.insert("extra_hosts".into(), Value::Sequence(hosts));
        }
        let unset: Vec<&str> = svc.get("environment").and_then(Value::as_mapping).into_iter().flat_map(|m| m.keys()).filter_map(Value::as_str).filter(|k| k.ends_with("_BASE_URL") && !env.contains_key(*k)).collect();
        if !unset.is_empty() {
            bail!("{name} has {} and the bench does not point it at its mock: the app could call a real provider, so it is not started (is `wiring` set in bench.yaml?)", unset.join(", "));
        }
    }
    if stores_in_memory() {
        volumes_in_memory(&mut doc, &stack.project);
    }
    std::fs::write(stack.compose_dir.join("compose.bench.yaml"), serde_yaml::to_string(&doc)?)?;
    track(stack);
    Ok(())
}

pub fn compose(stack: &Stack, args: &[&str], niced: bool) -> Result<String> {
    if args.first() == Some(&"up") {
        make_memory_dirs(stack)?;
    }
    let mut cmd = if niced {
        let mut c = Command::new("nice");
        c.args(["-n", "19", "docker"]);
        c
    } else {
        Command::new("docker")
    };
    cmd.args(["compose", "-p", &stack.project, "-f", "compose.bench.yaml"]).args(args).current_dir(&stack.compose_dir);
    if niced {
        cmd.env("COMPOSE_PARALLEL_LIMIT", "1");
    }
    let out = cmd.output().context("docker compose")?;
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    if !out.status.success() {
        let reason = text.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("no output");
        bail!("docker compose {} failed: {}\n{}", args.join(" "), reason.trim(), tail(&text, 60));
    }
    Ok(text)
}

/// Stacks brought up and not yet torn down, so a signal can tear them down.
static LIVE: std::sync::Mutex<Vec<(String, PathBuf)>> = std::sync::Mutex::new(Vec::new());

/// Anonymous volumes mounted by the project's containers, stopped ones included.
fn anonymous_volumes(project: &str) -> Vec<String> {
    let Ok(out) = Command::new("docker").args(["ps", "-aq", "--filter", &format!("label=com.docker.compose.project={project}")]).output() else { return vec![] };
    let ids: Vec<String> = String::from_utf8_lossy(&out.stdout).split_whitespace().map(String::from).collect();
    if ids.is_empty() {
        return vec![];
    }
    let Ok(out) = Command::new("docker").args(["inspect", "--format", "{{range .Mounts}}{{if eq .Type \"volume\"}}{{.Name}} {{end}}{{end}}"]).args(&ids).output() else { return vec![] };
    let names: Vec<String> = String::from_utf8_lossy(&out.stdout).split_whitespace().map(String::from).collect();
    names
        .into_iter()
        .filter(|v| {
            Command::new("docker")
                .args(["volume", "inspect", "--format", "{{json .Labels}}", v])
                .output()
                .is_ok_and(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).contains("\"com.docker.volume.anonymous\""))
        })
        .collect()
}

fn down_project(project: &str, dir: &Path, extra: &[&str]) -> Result<String> {
    // A container recreated by compose inherits its anonymous volumes, and `down -v` then leaves them.
    let anon = anonymous_volumes(project);
    let out = Command::new("docker").args(["compose", "-p", project, "-f", "compose.bench.yaml", "down", "-v", "--remove-orphans"]).args(extra).current_dir(dir).output().context("docker compose down")?;
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    for v in anon {
        let _ = Command::new("docker").args(["volume", "rm", &v]).output();
    }
    if out.status.success() {
        remove_memory_dir(project, dir);
    }
    LIVE.lock().unwrap().retain(|(p, _)| p != project);
    if !out.status.success() {
        bail!("docker compose down failed:\n{}", tail(&text, 60));
    }
    Ok(text)
}

/// Tears the stack down with its volumes, anonymous ones a recreate left behind included.
pub fn down(stack: &Stack, extra: &[&str]) -> Result<String> {
    down_project(&stack.project, &stack.compose_dir, extra)
}

/// Remembers a stack until `down`, for `down_all` on a signal.
pub fn track(stack: &Stack) {
    let mut l = LIVE.lock().unwrap();
    if !l.iter().any(|(p, _)| p == &stack.project) {
        l.push((stack.project.clone(), stack.compose_dir.clone()));
    }
}

/// Tears down every stack still up: the end of a run cut short by Ctrl-C or SIGTERM.
pub fn down_all() {
    let live: Vec<(String, PathBuf)> = LIVE.lock().unwrap().clone();
    for (p, d) in live {
        eprintln!("  tearing down {p}");
        let _ = down_project(&p, &d, &[]);
    }
}

pub fn tail(s: &str, lines: usize) -> String {
    let v: Vec<&str> = s.lines().collect();
    v[v.len().saturating_sub(lines)..].join("\n")
}

/// What `ops <args>` in the running worker answered: exit code, stdout, stderr.
pub struct OpsAnswer {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl OpsAnswer {
    /// Docker could not start `ops` in the container (126, 127): the image has no repair CLI.
    pub fn missing(&self) -> bool {
        self.code == 126 || self.code == 127 || self.stderr.contains("executable file not found")
    }
}

/// Runs the repair CLI (D5) in the running `worker` service, as its healthcheck does.
pub fn ops(stack: &Stack, args: &[&str]) -> Result<OpsAnswer> {
    let out = Command::new("docker")
        .args(["compose", "-p", &stack.project, "-f", "compose.bench.yaml", "exec", "-T", "worker", "ops"])
        .args(args)
        .current_dir(&stack.compose_dir)
        .output()
        .context("docker compose exec worker ops")?;
    Ok(OpsAnswer { code: out.status.code().unwrap_or(-1), stdout: String::from_utf8_lossy(&out.stdout).to_string(), stderr: String::from_utf8_lossy(&out.stderr).to_string() })
}

pub fn has_service(stack: &Stack, name: &str) -> bool {
    std::fs::read(stack.compose_dir.join("compose.bench.yaml"))
        .ok()
        .and_then(|b| serde_yaml::from_slice::<Value>(&b).ok())
        .is_some_and(|d| d.get("services").and_then(Value::as_mapping).is_some_and(|m| m.contains_key(name)))
}

/// Waits until the worker runs its feeds (`ops status --alive` exits 0). None when the stack has no
/// `worker` service or its image no repair CLI: then the api's readiness is all there is to wait for.
pub async fn wait_worker_alive(stack: &Stack, timeout: Duration) -> Result<Option<Duration>> {
    if !has_service(stack, "worker") {
        return Ok(None);
    }
    let start = Instant::now();
    let mut last = String::new();
    while start.elapsed() < timeout {
        let a = ops(stack, &["status", "--alive"])?;
        if a.code == 0 {
            return Ok(Some(start.elapsed()));
        }
        if a.missing() {
            return Ok(None);
        }
        last = format!("exit {}: {}", a.code, tail(&format!("{}{}", a.stdout, a.stderr), 3));
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    bail!("worker not alive within {}s (ops status --alive: {last})", timeout.as_secs())
}

/// Waits until the app says that it is ready. An app that has no such route is asked for its catalog, as before R9.
pub async fn wait_ready(client: &reqwest::Client, base: &str, timeout: Duration) -> Result<Duration> {
    let start = Instant::now();
    let mut path = READY;
    while start.elapsed() < timeout {
        if let Ok(r) = client.get(format!("{base}{path}")).timeout(Duration::from_secs(5)).send().await {
            match r.status().as_u16() {
                200 => return Ok(start.elapsed()),
                404 if path == READY => {
                    println!("  {READY} answers 404: this app has no readiness route (blueprint R9-8), the bench waits for {OLD_READY} instead");
                    path = OLD_READY;
                    continue;
                }
                _ => {}
            }
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    bail!("api not ready within {}s (GET {path})", timeout.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::get;
    use axum::Router;

    async fn serve(app: Router) -> String {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        base
    }

    #[tokio::test]
    async fn readiness_is_the_route_of_the_contract_and_the_catalog_only_without_it() {
        let (client, short) = (reqwest::Client::new(), Duration::from_millis(600));
        let catalog = || Router::new().route(OLD_READY, get(|| async { "{}" }));
        assert!(wait_ready(&client, &serve(catalog().route(READY, get(|| async { "{}" }))).await, short).await.is_ok());
        assert!(wait_ready(&client, &serve(catalog()).await, short).await.is_ok());
        // The catalog answers, but the app says it is still starting.
        let starting = serve(catalog().route(READY, get(|| async { axum::http::StatusCode::SERVICE_UNAVAILABLE }))).await;
        assert!(wait_ready(&client, &starting, short).await.is_err());
    }

    #[test]
    fn the_override_file_is_read_when_it_is_there() {
        let dir = std::env::temp_dir().join(format!("esdm-bench-compose-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("compose.yaml"), "services:\n  api:\n    build: .\n    image: x\n    environment: { APP_ROLE: api, KEY: \"${KEY:-}\" }\n    ports: [\"8080:3100\"]\n").unwrap();
        let st = Stack { dir: dir.clone(), compose_dir: dir.clone(), project: format!("compose-test-{}", std::process::id()), source: String::new() };
        let written = |with: &BTreeMap<String, String>| {
            write_compose(&st, 18160, with).unwrap();
            let d: Value = serde_yaml::from_slice(&std::fs::read(dir.join("compose.bench.yaml")).unwrap()).unwrap();
            LIVE.lock().unwrap().retain(|(p, _)| *p != st.project);
            d["services"]["api"].clone()
        };
        let set = BTreeMap::from([("KEY".to_string(), "k".to_string())]);
        assert!(!serde_yaml::to_string(&written(&set)).unwrap().contains("DEV_CONSOLE"));
        std::fs::write(dir.join("compose.override.yaml"), "services:\n  api:\n    environment:\n      DEV_CONSOLE: \"true\"\n").unwrap();
        let api = written(&set);
        assert_eq!(api["environment"]["DEV_CONSOLE"].as_str(), Some("true"));
        assert_eq!((api["environment"]["APP_ROLE"].as_str(), api["environment"]["KEY"].as_str()), (Some("api"), Some("k")));
        assert_eq!(api["ports"][0].as_str(), Some("127.0.0.1:18160:3100"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_local_secret_of_the_override_file_reaches_the_stack() {
        let dir = std::env::temp_dir().join(format!("esdm-bench-secret-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let deployed = "services:\n  eventstore:\n    image: postgres:16-alpine\n    environment: { POSTGRES_PASSWORD: \"${POSTGRES_PASSWORD:-}\" }\n    secrets: [eventstore]\n  \
                        api:\n    build: .\n    image: \"${COMPOSE_PROJECT_NAME:-x}-app\"\n    environment: { URL: \"postgres://app:${POSTGRES_PASSWORD:-}@eventstore\" }\n    ports: [\"8080:3100\"]\n\
                        secrets:\n  eventstore:\n    environment: POSTGRES_PASSWORD\n";
        std::fs::write(dir.join("compose.yaml"), deployed).unwrap();
        let st = Stack { dir: dir.clone(), compose_dir: dir.clone(), project: format!("secret-test-{}", std::process::id()), source: String::new() };
        let written = |local: &str| -> Value {
            std::fs::write(dir.join("compose.override.yaml"), local).unwrap();
            write_compose(&st, 18160, &BTreeMap::new()).unwrap();
            LIVE.lock().unwrap().retain(|(p, _)| *p != st.project);
            serde_yaml::from_slice(&std::fs::read(dir.join("compose.bench.yaml")).unwrap()).unwrap()
        };
        let store = "    ports: [\"127.0.0.1:5433:5432\"]\n  api:\n    environment: { URL: \"postgres://app:${POSTGRES_PASSWORD:-local}@eventstore\" }\n    ports: !override [\"127.0.0.1:8080:3100\"]\n";
        let d = written(&format!("services:\n  eventstore:\n    secrets: !reset []\n    environment: {{ POSTGRES_PASSWORD: local }}\n{store}"));
        let s = &d["services"];
        assert_eq!((s["eventstore"]["environment"]["POSTGRES_PASSWORD"].as_str(), s["api"]["environment"]["URL"].as_str()), (Some("local"), Some("postgres://app:local@eventstore")));
        assert!(s["eventstore"].get("secrets").and_then(Value::as_sequence).is_none_or(|l| l.is_empty()));
        assert!(s["eventstore"].get("ports").is_none());
        assert_eq!(s["api"]["ports"], serde_yaml::from_str::<Value>("[\"127.0.0.1:18160:3100\"]").unwrap());
        assert_eq!(s["api"]["image"].as_str(), Some("${COMPOSE_PROJECT_NAME:-x}-app"));
        // The other way: the secret stays and the local file says where its value is.
        std::fs::write(dir.join("local-secret"), "local").unwrap();
        let d = written(&format!("services:\n  eventstore:\n    environment: {{ POSTGRES_PASSWORD: local }}\n{store}secrets:\n  eventstore: !override\n    file: ./local-secret\n"));
        assert_eq!(d["secrets"]["eventstore"]["file"].as_str(), Some("./local-secret"));
        assert!(d["secrets"]["eventstore"].get("environment").is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn named_volumes_become_folders_in_memory() {
        let mut d: Value = serde_yaml::from_str("services: {}\nvolumes:\n  eventstore-data:\n  readstore-data: {}\n").unwrap();
        volumes_in_memory(&mut d, "p1");
        let opts = |v: &str| d["volumes"][v]["driver_opts"].clone();
        assert_eq!(opts("eventstore-data")["device"].as_str(), Some("/dev/shm/esdm-bench/p1/eventstore-data"));
        assert_eq!((opts("readstore-data")["type"].as_str(), opts("readstore-data")["o"].as_str()), (Some("none"), Some("bind")));
    }

    #[test]
    fn every_outbound_system_points_at_the_mock_or_the_app_is_not_started() {
        let cfg = Config::load(Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap();
        let mock = "http://host.docker.internal:1";
        let env = wiring_env(&cfg, "external-systems", mock).unwrap();
        assert_eq!((env["POSTBOX_BASE_URL"].as_str(), env["PSP_BASE_URL"].as_str()), ("http://host.docker.internal:1/postbox", "http://host.docker.internal:1/psp"));
        // A call whose key is empty is not sent.
        for (app, keys) in [("external-systems", ["POSTBOX_API_KEY", "PSP_API_KEY", "PSP_WEBHOOK_SECRET"].as_slice()), ("library", &["MAILER_API_KEY", "PAYMENTS_WEBHOOK_SECRET"])] {
            let env = wiring_env(&cfg, app, mock).unwrap();
            assert!(keys.iter().all(|k| env.get(*k).is_some_and(|v| !v.is_empty())), "{app}: {env:?}");
        }

        let dir = std::env::temp_dir().join(format!("esdm-bench-wiring-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("compose.yaml"), "services:\n  worker:\n    build: .\n    environment: { APP_ROLE: worker, POSTBOX_BASE_URL: \"${POSTBOX_BASE_URL:-}\" }\n").unwrap();
        let st = Stack { dir: dir.clone(), compose_dir: dir.clone(), project: format!("wiring-test-{}", std::process::id()), source: String::new() };
        let refused = write_compose(&st, 18160, &BTreeMap::new()).unwrap_err().to_string();
        assert!(refused.contains("worker has POSTBOX_BASE_URL"), "{refused}");
        assert!(!dir.join("compose.bench.yaml").exists());
        write_compose(&st, 18160, &env).unwrap();
        LIVE.lock().unwrap().retain(|(p, _)| *p != st.project);
        let mut lost = cfg;
        lost.apps.get_mut("external-systems").unwrap().wiring = Some("no/such/folder".into());
        assert!(wiring_env(&lost, "external-systems", mock).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
