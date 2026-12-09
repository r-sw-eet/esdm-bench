//! bench.yaml: apps, targets, ports.

use anyhow::{bail, Context, Result};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Deserialize)]
pub struct Config {
    pub workspace: String,
    pub ports: Ports,
    pub webhook_secret: String,
    pub apps: BTreeMap<String, AppCfg>,
    pub targets: BTreeMap<String, TargetCfg>,
    /// Variants of a target: the same generator with other options, run as a target of its own.
    #[serde(default)]
    pub variants: BTreeMap<String, Variant>,
    /// Generator bugs seen in runs: shown with the results, never fixed by the bench.
    #[serde(default)]
    pub known_issues: Vec<KnownIssue>,
    #[serde(skip)]
    pub root: PathBuf,
}

#[derive(Debug, Deserialize, Clone)]
pub struct Variant {
    pub base: String,
    #[serde(default)]
    pub options: BTreeMap<String, String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct KnownIssue {
    pub app: String,
    pub target: String,
    pub note: String,
}

impl Config {
    pub fn notes_for(&self, app: &str, target: &str) -> Vec<String> {
        self.known_issues.iter().filter(|k| k.app == app && k.target == target).map(|k| k.note.clone()).collect()
    }
}

#[derive(Debug, Deserialize, Clone, Copy)]
pub struct Ports {
    pub api: u16,
    pub mock: u16,
}

#[derive(Debug, Deserialize, Clone)]
pub struct AppCfg {
    pub model: String,
    #[serde(default)]
    pub wiring: Option<String>,
    /// The BPMN file the model was mapped from, next to the model as `authoring/`.
    #[serde(default)]
    pub authoring: Option<String>,
    /// Only `conform` uses the app: it has a C4 scenario and no workload.
    #[serde(default)]
    pub conform_only: bool,
}

#[derive(Debug, Deserialize, Clone)]
pub struct TargetCfg {
    pub repo: String,
    pub generator: String,
    pub generate: Vec<String>,
    #[serde(default)]
    pub options: BTreeMap<String, String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    pub example: String,
    #[serde(default)]
    pub m2_overlay: bool,
}

impl Config {
    pub fn load(root: &Path) -> Result<Config> {
        let path = root.join("bench.yaml");
        let mut cfg: Config = serde_yaml::from_slice(&std::fs::read(&path).with_context(|| format!("read {}", path.display()))?)?;
        cfg.root = root.to_path_buf();
        cfg.expand_variants()?;
        Ok(cfg)
    }

    /// Turns every variant into a full target: its base with the variant's options and env on top.
    fn expand_variants(&mut self) -> Result<()> {
        for (name, v) in self.variants.clone() {
            if self.targets.contains_key(&name) {
                bail!("variant `{name}` has the name of a target");
            }
            let Some(base) = self.targets.get(&v.base) else {
                bail!("variant `{name}` names the unknown base target `{}`", v.base);
            };
            let mut t = base.clone();
            t.options.extend(v.options);
            t.env.extend(v.env);
            self.targets.insert(name, t);
        }
        Ok(())
    }

    pub fn workspace(&self) -> PathBuf {
        expand_home(&self.workspace)
    }

    pub fn app(&self, name: &str) -> Result<&AppCfg> {
        match self.apps.get(name) {
            Some(a) => Ok(a),
            None => bail!("unknown app `{name}` (bench.yaml has: {})", self.apps.keys().cloned().collect::<Vec<_>>().join(", ")),
        }
    }

    pub fn target(&self, name: &str) -> Result<&TargetCfg> {
        match self.targets.get(name) {
            Some(t) => Ok(t),
            None => bail!("unknown target `{name}` (bench.yaml has: {})", self.targets.keys().cloned().collect::<Vec<_>>().join(", ")),
        }
    }

    pub fn data(&self) -> PathBuf {
        self.root.join("data")
    }
}

pub fn expand_home(p: &str) -> PathBuf {
    match p.strip_prefix("~/") {
        Some(rest) => PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(rest),
        None => PathBuf::from(p),
    }
}

/// Splits a comma list, with `all` meaning every key.
pub fn pick_list(arg: &str, all: impl Iterator<Item = String>) -> Vec<String> {
    if arg == "all" {
        all.collect()
    } else {
        arg.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_variant_is_its_base_with_options_on_top() {
        let yaml = r#"
workspace: ~/x
ports: { api: 1, mock: 2 }
webhook_secret: s
apps: {}
targets:
  py:
    repo: r
    generator: g
    generate: [gen]
    options: { a: "1", server: gunicorn }
    example: py
variants:
  "py+granian":
    base: py
    options: { server: granian }
"#;
        let mut cfg: Config = serde_yaml::from_str(yaml).unwrap();
        cfg.expand_variants().unwrap();
        let v = &cfg.targets["py+granian"];
        assert_eq!(v.generator, "g");
        assert_eq!(v.options["server"], "granian");
        assert_eq!(v.options["a"], "1");
        assert_eq!(cfg.targets["py"].options["server"], "gunicorn");
    }
}
