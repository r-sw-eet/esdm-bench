//! Workload format: an ordered command list, a query mix and the expected end state, all derived
//! from one seed. Files live under data/workloads/<app>/s<scale>-seed<seed>/.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::{BufRead, BufWriter, Write};
use std::path::{Path, PathBuf};

/// Bumped whenever a generator changes its output for the same seed.
pub const FORMAT_VERSION: u32 = 7;

/// The id every stack refuses as unknown: the C4 suite's fixed probe.
pub const UNKNOWN_ID: &str = "00000000-0000-0000-0000-000000000000";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Cmd {
    pub seq: u64,
    /// Commands with the same key never overtake each other (an entity, or a consistency key).
    pub key: String,
    pub kind: String,
    /// `<context>/<command>`, or an inbound route such as `hooks/psp/payment-settled`.
    pub path: String,
    /// `"$name"` string values are replaced by the id captured under that name.
    pub body: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture: Option<String>,
    pub expect: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sign: Option<Sign>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolve: Option<Resolve>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<Track>,
    /// A name set once this command did what the workload expects, for `after` on other keys.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark: Option<String>,
    /// Marks or captures this one builds on: its time limit starts behind them, and it is skipped when one is lost.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<String>,
}

/// An inbound webhook: HMAC-SHA256 of the raw body, lowercase hex (proposal 0010).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Sign {
    pub header: String,
    pub valid: bool,
}

/// Waits until a read shows a row, before the command is sent: an id the client never sees in a
/// response (a policy mints it), or a state another reaction must reach first.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Resolve {
    pub query: String,
    pub page_size: u32,
    pub match_field: String,
    /// Usually a placeholder such as `$req-12`.
    pub match_value: String,
    /// Further fields the row must have, values may be placeholders.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub where_eq: BTreeMap<String, String>,
    pub field: String,
    /// Absent: only wait, capture nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture: Option<String>,
    /// A tracked timer id (placeholders joined with `|`) whose effect the matched row proves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub witness: Option<String>,
}

impl Resolve {
    pub fn new(query: &str, page_size: u32, match_field: &str, match_value: &str, capture: Option<&str>) -> Self {
        Resolve {
            query: query.into(),
            page_size,
            match_field: match_field.into(),
            match_value: match_value.into(),
            where_eq: BTreeMap::new(),
            field: "id".into(),
            capture: capture.map(Into::into),
            witness: None,
        }
    }

    pub fn witness(mut self, timer_id: &str) -> Self {
        self.witness = Some(timer_id.into());
        self
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum Track {
    /// A process-manager timer: `id` should show up in the timer observer `after_ms` after the ack.
    /// With `due`, the timer is due no earlier than the moment that row first shows (a past date).
    Timer {
        id: String,
        after_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        due: Option<Resolve>,
    },
    /// An outbound call: the mock should receive a body holding `token`.
    Outbound { system: String, token: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Query {
    pub kind: String,
    pub path: String,
    pub expect: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum Check {
    /// A read-side check. With `page_size`, every page is read (a scan).
    Query {
        name: String,
        query: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        page_size: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        total: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        total_min: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        total_max: Option<u64>,
        /// Rows that must be present, compared on the fields they list.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        rows: Vec<Value>,
        /// Ids that may be present beyond `rows` (an outcome that depends on timing).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        optional_ids: Vec<String>,
        /// No row beyond `rows` and `optional_ids`.
        #[serde(default)]
        exact: bool,
        /// Polled after the last write to measure projection catch-up.
        #[serde(default)]
        converge: bool,
        /// The fields that identify a row, `id` unless the client never learns the id.
        #[serde(default = "id_key", skip_serializing_if = "is_id_key")]
        key: Vec<String>,
    },
    /// No row of the list may have one of `values` in `field`; `why` names the rule such a row breaks.
    Never { name: String, query: String, page_size: u32, field: String, values: Vec<String>, why: String },
    /// The outbound mock must have answered 2xx at least once for every token, and at least
    /// `min_calls` times in all.
    Mock {
        name: String,
        system: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tokens: Vec<String>,
        #[serde(default)]
        min_calls: u64,
        converge: bool,
    },
    /// The `/_dev/events` window (50 rows) holds only known aggregates and no repeated settle.
    Events { name: String, aggregates: Vec<String>, unique_per_aggregate: Vec<String> },
}

pub fn id_key() -> Vec<String> {
    vec!["id".into()]
}

fn is_id_key(k: &[String]) -> bool {
    k.len() == 1 && k[0] == "id"
}

impl Check {
    pub fn name(&self) -> &str {
        match self {
            Check::Query { name, .. } | Check::Never { name, .. } | Check::Mock { name, .. } | Check::Events { name, .. } => name,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Observers {
    /// Timer observer: a list whose rows' `id` show when a timer has fired.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timer_query: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timer_page_size: Option<u32>,
    /// More lists polled the same way, for a timer whose effect shows in several states.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub timer_more_queries: Vec<String>,
    /// Row fields joined with `|` that name the tracked timer (default: `id`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub timer_key: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Meta {
    pub format: u32,
    pub app: String,
    pub scale: f64,
    pub seed: u64,
    pub description: String,
    pub entities: BTreeMap<String, u64>,
    pub commands: u64,
    pub commands_by_kind: BTreeMap<String, u64>,
    pub expected_refusals: u64,
    pub queries: u64,
    pub queries_by_kind: BTreeMap<String, u64>,
    #[serde(default)]
    pub observers: Observers,
}

pub struct Workload {
    pub meta: Meta,
    pub commands: Vec<Cmd>,
    pub queries: Vec<Query>,
    pub checks: Vec<Check>,
}

/// What an app generator hands back before the counts are filled in.
pub struct Draft {
    pub description: String,
    pub entities: BTreeMap<String, u64>,
    pub commands: Vec<Cmd>,
    pub queries: Vec<Query>,
    pub checks: Vec<Check>,
    pub observers: Observers,
}

impl Draft {
    pub fn finish(self, app: &str, scale: f64, seed: u64) -> Workload {
        let mut by_kind = BTreeMap::new();
        let mut refusals = 0;
        for c in &self.commands {
            *by_kind.entry(c.kind.clone()).or_insert(0) += 1;
            if c.expect >= 400 {
                refusals += 1;
            }
        }
        let mut q_kind = BTreeMap::new();
        for q in &self.queries {
            *q_kind.entry(q.kind.clone()).or_insert(0) += 1;
        }
        Workload {
            meta: Meta {
                format: FORMAT_VERSION,
                app: app.to_string(),
                scale,
                seed,
                description: self.description,
                entities: self.entities,
                commands: self.commands.len() as u64,
                commands_by_kind: by_kind,
                expected_refusals: refusals,
                queries: self.queries.len() as u64,
                queries_by_kind: q_kind,
                observers: self.observers,
            },
            commands: self.commands,
            queries: self.queries,
            checks: self.checks,
        }
    }
}

/// Builds the command list in simulated time: every entity schedules its own lifecycle, and the
/// merge by time interleaves them the way real traffic does.
#[derive(Default)]
pub struct Timeline {
    items: Vec<(f64, u64, Cmd)>,
    n: u64,
}

impl Timeline {
    pub fn push(&mut self, t: f64, key: &str, kind: &str, path: &str, body: Value, expect: u16) -> &mut Cmd {
        self.n += 1;
        self.items.push((
            t,
            self.n,
            Cmd {
                seq: 0,
                key: key.to_string(),
                kind: kind.to_string(),
                path: path.to_string(),
                body,
                capture: None,
                expect,
                sign: None,
                resolve: None,
                track: None,
                mark: None,
                after: vec![],
            },
        ));
        &mut self.items.last_mut().unwrap().2
    }

    pub fn track_last(&mut self, track: Track) {
        if let Some(last) = self.items.last_mut() {
            last.2.track = Some(track);
        }
    }

    pub fn finish(mut self) -> Vec<Cmd> {
        self.items.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        self.items
            .into_iter()
            .enumerate()
            .map(|(i, (_, _, mut c))| {
                c.seq = i as u64 + 1;
                c
            })
            .collect()
    }
}

pub fn scaled(base: u64, scale: f64) -> u64 {
    ((base as f64 * scale).round() as u64).max(1)
}

/// How many queries the read phase fires.
pub fn read_count(scale: f64) -> usize {
    ((3000.0 * scale).round() as usize).max(200)
}

pub fn dir_for(root: &Path, app: &str, scale: f64, seed: u64) -> PathBuf {
    root.join(app).join(format!("s{}-seed{}", scale_tag(scale), seed))
}

pub fn scale_tag(scale: f64) -> String {
    let s = format!("{scale}");
    s.replace('.', "_")
}

pub fn save(w: &Workload, dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    write_ndjson(&dir.join("commands.ndjson"), &w.commands)?;
    write_ndjson(&dir.join("queries.ndjson"), &w.queries)?;
    std::fs::write(dir.join("expect.json"), serde_json::to_vec_pretty(&w.checks)?)?;
    std::fs::write(dir.join("meta.json"), serde_json::to_vec_pretty(&w.meta)?)?;
    Ok(())
}

pub fn load(dir: &Path) -> Result<Workload> {
    let meta: Meta = serde_json::from_slice(&std::fs::read(dir.join("meta.json")).with_context(|| format!("no workload in {}", dir.display()))?)?;
    if meta.format != FORMAT_VERSION {
        bail!("workload {} has format {}, this build writes {}: regenerate it", dir.display(), meta.format, FORMAT_VERSION);
    }
    Ok(Workload {
        commands: read_ndjson(&dir.join("commands.ndjson"))?,
        queries: read_ndjson(&dir.join("queries.ndjson"))?,
        checks: serde_json::from_slice(&std::fs::read(dir.join("expect.json"))?)?,
        meta,
    })
}

fn write_ndjson<T: Serialize>(path: &Path, rows: &[T]) -> Result<()> {
    let mut f = BufWriter::new(std::fs::File::create(path)?);
    for r in rows {
        serde_json::to_writer(&mut f, r)?;
        f.write_all(b"\n")?;
    }
    f.flush()?;
    Ok(())
}

fn read_ndjson<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<Vec<T>> {
    let f = std::io::BufReader::new(std::fs::File::open(path)?);
    let mut out = Vec::new();
    for (i, line) in f.lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        out.push(serde_json::from_str(&line).with_context(|| format!("{}:{}", path.display(), i + 1))?);
    }
    Ok(out)
}

/// Percent-encodes a query-string value: every byte outside the unreserved set.
pub fn enc(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// An ISO date `days` after 2019-01-01.
pub fn date_from_day(days: i64) -> String {
    let base = chrono::NaiveDate::from_ymd_opt(2019, 1, 1).unwrap();
    (base + chrono::Duration::days(days)).format("%Y-%m-%d").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn timeline_orders_by_time_then_insertion() {
        let mut t = Timeline::default();
        t.push(2.0, "a", "late", "x/y", json!({}), 200);
        t.push(1.0, "b", "early", "x/y", json!({}), 200);
        t.push(1.0, "c", "early-second", "x/y", json!({}), 200);
        let cmds = t.finish();
        let kinds: Vec<_> = cmds.iter().map(|c| c.kind.as_str()).collect();
        assert_eq!(kinds, ["early", "early-second", "late"]);
        assert_eq!(cmds.iter().map(|c| c.seq).collect::<Vec<_>>(), [1, 2, 3]);
    }

    #[test]
    fn every_capture_has_exactly_one_producer_in_every_app() {
        for app in crate::apps::APPS {
            let w = crate::apps::generate(app, 0.25, 1).unwrap();
            let mut by: std::collections::HashMap<&str, Vec<u64>> = Default::default();
            for c in &w.commands {
                for name in c.capture.iter().chain(c.resolve.as_ref().and_then(|r| r.capture.as_ref())) {
                    by.entry(name).or_default().push(c.seq);
                }
            }
            let twice: Vec<_> = by.iter().filter(|(_, s)| s.len() > 1).take(3).collect();
            assert!(twice.is_empty(), "{app}: captures with two producers, the later one can catch another row: {twice:?}");
        }
    }

    /// The first wait of a key has no predecessor there, so only `after` or a name set by the awaited
    /// command keeps its time limit from running while that command is still queued.
    #[test]
    fn every_first_wait_of_a_library_key_stands_behind_an_earlier_command() {
        let w = crate::apps::generate("library", 0.25, 1).unwrap();
        let marks: std::collections::HashMap<&str, u64> = w.commands.iter().filter_map(|c| c.mark.as_deref().map(|m| (m, c.seq))).collect();
        assert_eq!(marks.len(), w.commands.iter().filter(|c| c.mark.is_some()).count(), "a mark names one command");
        let mut names = marks.clone();
        names.extend(w.commands.iter().flat_map(|c| c.capture.iter().chain(c.resolve.iter().filter_map(|r| r.capture.as_ref())).map(|n| (n.as_str(), c.seq))));
        let mut keys = std::collections::HashSet::new();
        let (mut first_waits, mut returns) = (0, 0);
        for c in &w.commands {
            for m in &c.after {
                assert!(names.get(m.as_str()).is_some_and(|s| *s < c.seq), "#{} {} waits for {m}, which no earlier command sets", c.seq, c.kind);
            }
            if keys.insert(c.key.as_str()) && c.path.is_empty() {
                first_waits += 1;
                assert!(!c.after.is_empty(), "#{} {} starts its key and names nothing it waits for", c.seq, c.kind);
            }
            if c.kind == "await-returned" {
                returns += 1;
                assert!(!c.after.is_empty(), "#{} waits for a return on another key", c.seq);
            }
        }
        assert!(first_waits > 100 && returns > 10, "{first_waits} {returns}");
    }

    #[test]
    fn enc_escapes_umlauts_and_plus() {
        assert_eq!(enc("Fräsen C++"), "Fr%C3%A4sen%20C%2B%2B");
    }
}

/// A read that shows a mixed-phase write landed: `{id}` is the id the write answered with,
/// `{body.x}` a field of the request body. A row counts when every `(field, value)` pair matches.
#[derive(Debug, Clone, Copy)]
pub struct Probe {
    pub kind: &'static str,
    pub query: &'static str,
    pub fields: &'static [(&'static str, &'static str)],
    /// The page size to page through the list with, newest pages first; None reads the query once.
    pub scan: Option<u32>,
}

/// A probe with its placeholders filled for one write.
#[derive(Debug, Clone, PartialEq)]
pub struct Filled {
    pub query: String,
    pub want: Vec<(String, String)>,
}

impl Probe {
    pub const fn new(kind: &'static str, query: &'static str, fields: &'static [(&'static str, &'static str)]) -> Probe {
        Probe { kind, query, fields, scan: None }
    }

    pub const fn scanned(self) -> Probe {
        self.scanned_by(200)
    }

    /// Pages within a query's own pageSize cap.
    pub const fn scanned_by(self, page_size: u32) -> Probe {
        Probe { scan: Some(page_size), ..self }
    }

    /// None when a placeholder cannot be filled from the answer or the body.
    pub fn fill(&self, id: Option<&str>, body: &Value) -> Option<Filled> {
        let value = |t: &str| -> Option<String> {
            match t {
                "{id}" => id.map(String::from),
                v if v.starts_with("{body.") => scalar(body.get(&v[6..v.len() - 1])?),
                v => Some(v.to_string()),
            }
        };
        let mut query = self.query.to_string();
        while let Some(i) = query.find('{') {
            let j = query[i..].find('}')? + i;
            let v = value(&query[i..=j])?;
            query.replace_range(i..=j, &enc(&v));
        }
        let want = self.fields.iter().map(|(f, v)| Some((f.to_string(), value(v)?))).collect::<Option<Vec<_>>>()?;
        Some(Filled { query, want })
    }
}

impl Filled {
    pub fn hit(&self, rows: &[Value]) -> bool {
        rows.iter().any(|r| self.want.iter().all(|(f, v)| r.get(f).is_some_and(|got| same(got, v))))
    }
}

/// Numbers compare by value, as `1117.0` sent may read back as `1117`; the rest as text.
fn same(got: &Value, want: &str) -> bool {
    match (got.as_f64(), want.parse::<f64>()) {
        (Some(g), Ok(w)) if got.is_number() => g == w,
        _ => scalar(got).as_deref() == Some(want),
    }
}

/// Strings as they are, numbers and booleans as JSON text; anything else does not compare.
fn scalar(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(_) | Value::Bool(_) => Some(v.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod probe_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_probe_fills_answer_id_and_body_fields() {
        let p = Probe::new("k", "c/list?copyId={body.id}", &[("readerId", "{body.readerId}")]);
        let f = p.fill(None, &json!({"id": "c 1", "readerId": "r1"})).unwrap();
        assert_eq!(f.query, "c/list?copyId=c%201");
        assert_eq!(f.want, vec![("readerId".to_string(), "r1".to_string())]);
        assert!(Probe::new("k", "t/get?id={id}", &[("id", "{id}")]).fill(None, &Value::Null).is_none());
    }

    #[test]
    fn every_pair_must_match_and_booleans_compare_as_text() {
        let f = Filled { query: String::new(), want: vec![("id".into(), "a".into()), ("completed".into(), "true".into())] };
        assert!(f.hit(&[json!({"id": "b", "completed": true}), json!({"id": "a", "completed": true})]));
        assert!(!f.hit(&[json!({"id": "a", "completed": false})]));
        assert!(!f.hit(&[json!({"id": "a"})]));
    }

    #[test]
    fn a_whole_amount_matches_whatever_way_the_read_side_writes_it() {
        let f = Probe::new("k", "q/get?id={body.id}", &[("amount", "{body.amount}")]).fill(None, &json!({"id": "q1", "amount": 1117.0})).unwrap();
        assert!(f.hit(&[json!({"amount": 1117})]) && f.hit(&[json!({"amount": 1117.0})]));
        assert!(!f.hit(&[json!({"amount": 1117.5})]) && !f.hit(&[json!({"amount": "1117.0x"})]));
    }
}
