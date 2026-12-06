//! One target's app as a Docker Compose stack in data/stacks/<app>-<target>/: generated from the
//! canonical model (or copied from the repo's example), only the api published, on the bench port.

use crate::config::{AppCfg, Config, TargetCfg};
use anyhow::{anyhow, bail, Context, Result};
use serde_yaml::{Mapping, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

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
    for (sub, inbound) in [("outbound", false), ("inbound", true)] {
        let Ok(rd) = std::fs::read_dir(dir.join(sub)) else { continue };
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

/// Writes compose.bench.yaml: only `api` published (on 127.0.0.1), wiring env on every app service.
pub fn write_compose(stack: &Stack, api_port: u16, env: &BTreeMap<String, String>) -> Result<()> {
    let src = std::fs::read(stack.compose_dir.join("compose.yaml"))?;
    let mut doc: Value = serde_yaml::from_slice(&src)?;
    let own = app_services(&doc);
    let services = doc.get_mut("services").and_then(Value::as_mapping_mut).ok_or_else(|| anyhow!("compose.yaml has no services"))?;
    for (name, svc) in services.iter_mut() {
        let name = name.as_str().unwrap_or("");
        let Some(svc) = svc.as_mapping_mut() else { continue };
        if name == "api" {
            let internal = svc
                .get("ports")
                .and_then(Value::as_sequence)
                .and_then(|p| p.first())
                .and_then(|p| p.as_str().map(String::from).or_else(|| p.as_u64().map(|n| n.to_string())))
                .and_then(|p| p.rsplit(':').next().map(String::from))
                .unwrap_or_else(|| "8080".into());
            svc.insert("ports".into(), Value::Sequence(vec![Value::String(format!("127.0.0.1:{api_port}:{internal}"))]));
        } else {
            svc.remove("ports");
        }
        if !env.is_empty() && own.iter().any(|o| o == name) {
            let mut merged = Mapping::new();
            match svc.get("environment") {
                Some(Value::Mapping(m)) => merged = m.clone(),
                Some(Value::Sequence(list)) => {
                    for item in list {
                        if let Some((k, v)) = item.as_str().and_then(|s| s.split_once('=')) {
                            merged.insert(k.into(), v.into());
                        }
                    }
                }
                _ => {}
            }
            for (k, v) in env {
                merged.insert(k.clone().into(), v.clone().into());
            }
            svc.insert("environment".into(), Value::Mapping(merged));
            let mut hosts = svc.get("extra_hosts").and_then(Value::as_sequence).cloned().unwrap_or_default();
            hosts.push("host.docker.internal:host-gateway".into());
            svc.insert("extra_hosts".into(), Value::Sequence(hosts));
        }
    }
    std::fs::write(stack.compose_dir.join("compose.bench.yaml"), serde_yaml::to_string(&doc)?)?;
    track(stack);
    Ok(())
}

pub fn compose(stack: &Stack, args: &[&str], niced: bool) -> Result<String> {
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
        bail!("docker compose {} failed:\n{}", args.join(" "), tail(&text, 60));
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

/// Polls `GET /_dev/catalog` until 200: the C4 readiness signal.
pub async fn wait_ready(client: &reqwest::Client, base: &str, timeout: Duration) -> Result<Duration> {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if let Ok(r) = client.get(format!("{base}/_dev/catalog")).timeout(Duration::from_secs(5)).send().await {
            if r.status().as_u16() == 200 {
                return Ok(start.elapsed());
            }
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    bail!("api not ready within {}s", timeout.as_secs())
}
