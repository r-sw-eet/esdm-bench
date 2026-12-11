//! The C4 scenarios against their golden answers (1001 section 5), by the runner contract of
//! `esdm-extensions/conformance/README.md`, steps 4 to 7.

use super::super::*;
use super::lab::Lab;
use crate::client::hmac_hex;
use crate::mock::Behaviour;

type Captures = BTreeMap<String, String>;

#[derive(Debug, Clone)]
struct Record {
    step: bool,
    key: String,
    status: u16,
    body: Value,
}

fn text<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str)
}

/// `$NAME` becomes the captured value; a `$` that starts no known name stays.
fn fill(t: &str, caps: &Captures) -> String {
    let mut out = String::new();
    let mut rest = t;
    while let Some(i) = rest.find('$') {
        out.push_str(&rest[..i]);
        let tail = &rest[i + 1..];
        let n = tail.find(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-').unwrap_or(tail.len());
        let hit = (1..=n).rev().find_map(|n| caps.get(&tail[..n]).map(|v| (n, v)));
        match hit {
            Some((n, v)) => {
                out.push_str(v);
                rest = &tail[n..];
            }
            None => {
                out.push('$');
                rest = tail;
            }
        }
    }
    out + rest
}

fn fill_all(v: &Value, caps: &Captures) -> Value {
    match v {
        Value::String(s) => json!(fill(s, caps)),
        Value::Array(l) => l.iter().map(|x| fill_all(x, caps)).collect(),
        Value::Object(o) => o.iter().map(|(k, x)| (k.clone(), fill_all(x, caps))).collect::<serde_json::Map<_, _>>().into(),
        _ => v.clone(),
    }
}

fn canonical(v: &Value) -> String {
    match v {
        Value::Array(l) => format!("[{}]", l.iter().map(canonical).collect::<Vec<_>>().join(",")),
        Value::Object(o) => {
            let mut keys: Vec<&String> = o.keys().collect();
            keys.sort();
            format!("{{{}}}", keys.iter().map(|k| format!("{}:{}", json!(k), canonical(&o[*k]))).collect::<Vec<_>>().join(","))
        }
        _ => v.to_string(),
    }
}

fn rows_of(body: &Value) -> Option<&Vec<Value>> {
    body.as_array().or_else(|| body.get("items").and_then(Value::as_array))
}

fn capture(caps: &mut Captures, step: &Value, answer: &Value) {
    let named = text(step, "capture");
    if step.get("post").is_some() {
        if let (Some(id), Some(name)) = (text(answer, "id"), named.or(text(step, "name"))) {
            if named.is_some() || !caps.values().any(|c| c == id) {
                caps.insert(name.to_string(), id.to_string());
            }
        }
        return;
    }
    let (Some(name), Some(rows)) = (named, rows_of(answer)) else { return };
    let field = text(step, "capture_field").unwrap_or("id");
    let mut rows: Vec<&Value> = rows.iter().collect();
    rows.sort_by_key(|r| canonical(r));
    let free = rows.iter().filter_map(|r| text(r, field)).find(|v| !caps.values().any(|c| c == v));
    if let Some(v) = free.map(String::from) {
        caps.insert(name.to_string(), v);
    }
}

fn camel(k: &str) -> String {
    let mut out = String::new();
    let mut up = false;
    for c in k.chars() {
        if c == '_' {
            up = true;
        } else {
            out.extend(if up { c.to_uppercase().collect::<Vec<_>>() } else { vec![c] });
            up = false;
        }
    }
    out
}

fn mask(v: &Value, caps: &Captures) -> Value {
    match v {
        Value::String(s) => match caps.iter().find(|(_, c)| *c == s) {
            Some((name, _)) => json!(format!("«{name}»")),
            None => v.clone(),
        },
        Value::Array(l) => l.iter().map(|x| mask(x, caps)).collect(),
        Value::Object(o) => o.iter().map(|(k, x)| (camel(k), mask(x, caps))).collect::<serde_json::Map<_, _>>().into(),
        _ => v.clone(),
    }
}

fn normalize(endpoint: &str, keeps_order: bool, caps: &Captures, body: &Value) -> Value {
    if endpoint == "GET _dev/events" {
        let row = |r: &Value| {
            let name = text(r, "event").unwrap_or("").rsplit('.').next().unwrap_or("").replace('_', "-").to_lowercase();
            json!({ "aggregate": text(r, "aggregate").unwrap_or("").to_lowercase(), "aggregateId": mask(&r["aggregate_id"], caps), "event": name, "playhead": r["playhead"], "payload": mask(&r["payload"], caps) })
        };
        if let Some(l) = body.as_array() {
            return l.iter().map(row).collect();
        }
    }
    let sort = |v: &mut Value| {
        if let Some(l) = v.as_array_mut() {
            l.sort_by_key(canonical);
        }
    };
    let mut out = mask(body, caps);
    if out.is_array() {
        sort(&mut out);
    } else if !keeps_order {
        if let Some(items) = out.get_mut("items") {
            sort(items);
        }
    }
    out
}

fn flatten(v: &Value, at: &str, out: &mut BTreeMap<String, String>) {
    match v {
        Value::Object(o) if !o.is_empty() => o.iter().for_each(|(k, x)| flatten(x, &format!("{at}.{k}"), out)),
        Value::Array(l) if !l.is_empty() => l.iter().enumerate().for_each(|(i, x)| flatten(x, &format!("{at}[{i}]"), out)),
        _ => {
            out.insert(at.to_string(), canonical(v));
        }
    }
}

/// fnmatch with `*` and `?`; nothing in the registry uses a character class.
fn glob(p: &str, t: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (p.chars().collect(), t.chars().collect());
    let mut hit = vec![vec![false; t.len() + 1]; p.len() + 1];
    hit[0][0] = true;
    for i in 1..=p.len() {
        hit[i][0] = hit[i - 1][0] && p[i - 1] == '*';
        for j in 1..=t.len() {
            hit[i][j] = if p[i - 1] == '*' { hit[i - 1][j] || hit[i][j - 1] } else { hit[i - 1][j - 1] && (p[i - 1] == '?' || p[i - 1] == t[j - 1]) };
        }
    }
    hit[p.len()][t.len()]
}

#[derive(Debug, PartialEq, PartialOrd, Eq, Ord)]
struct Divergence {
    record: String,
    field: String,
    golden: String,
    got: String,
    masked: bool,
}

fn compare(golden: &[Record], got: &[Record], registry: &[Value], target: &str) -> Vec<Divergence> {
    let masked = |record: &str, field: &str| {
        registry.iter().any(|e| {
            glob(text(e, "endpoint").unwrap_or(""), record) && glob(text(e, "field").unwrap_or(""), field) && e.get("targets").and_then(Value::as_array).is_none_or(|l| l.iter().any(|t| t == target))
        })
    };
    let mut out = Vec::new();
    let mut add = |record: &str, field: &str, golden: &str, got: &str| out.push(Divergence { record: record.into(), field: field.into(), golden: golden.into(), got: got.into(), masked: masked(record, field) });
    let same = |a: &Record, b: &Record| a.step == b.step && a.key == b.key;
    for g in golden {
        let Some(r) = got.iter().find(|r| same(g, r)) else {
            add(&g.key, "record", "present", "absent");
            continue;
        };
        let fields = |r: &Record| {
            let mut m = BTreeMap::from([("status".to_string(), r.status.to_string())]);
            flatten(&r.body, "body", &mut m);
            m
        };
        let (a, b) = (fields(g), fields(r));
        for k in a.keys().chain(b.keys()).collect::<BTreeSet<_>>() {
            let show = |m: &BTreeMap<String, String>| m.get(k).cloned().unwrap_or("absent".into());
            if a.get(k) != b.get(k) {
                add(&g.key, k, &show(&a), &show(&b));
            }
        }
    }
    for r in got.iter().filter(|r| !golden.iter().any(|g| same(g, r))) {
        add(&r.key, "record", "absent", "present");
    }
    out.sort();
    out
}

struct Runner<'l, 'a> {
    lab: &'l Lab<'a>,
    caps: Captures,
    sorted: BTreeSet<String>,
    signature: String,
}

impl Runner<'_, '_> {
    fn record(&self, step: &Value, endpoint: &str, is_step: bool, status: u16, body: &Value) -> Record {
        let query = endpoint.trim_start_matches("GET ").split('?').next().unwrap_or("");
        Record { step: is_step, key: format!("{endpoint}#{}", text(step, "name").unwrap_or("")), status, body: normalize(endpoint, self.sorted.contains(query), &self.caps, body) }
    }

    async fn post(&self, step: &Value) -> super::lab::Ans {
        let body = fill_all(step.get("body").unwrap_or(&json!({})), &self.caps).to_string();
        let key = if step["signed"] == true { self.lab.cx.api.secret.clone() } else { "not-the-secret".into() };
        let sig = hmac_hex(key.as_bytes(), body.as_bytes());
        let headers: Vec<(&str, &str)> = if step.get("signed").is_some() { vec![(&self.signature, &sig)] } else { vec![] };
        self.lab.request("POST", &fill(text(step, "post").unwrap_or(""), &self.caps), &headers, Some(&body), Duration::from_secs(30)).await
    }

    async fn get(&self, path: &str) -> (u16, Value) {
        if let Some(system) = path.strip_prefix("mock/").and_then(|p| p.strip_suffix("/calls")) {
            return (200, self.mock_calls(system));
        }
        let a = self.lab.get(&fill(path, &self.caps)).await;
        (a.status, if a.body.is_null() && !a.raw.trim().is_empty() && a.raw.trim() != "null" { json!(a.raw) } else { a.body })
    }

    /// What the mock of the scenarios answers: the capability called last and its number of calls.
    fn mock_calls(&self, system: &str) -> Value {
        let calls: Vec<crate::mock::Call> = self.lab.cx.mock.map(|m| m.lock().unwrap().calls.iter().filter(|c| c.system == system).cloned().collect()).unwrap_or_default();
        let Some(last) = calls.last() else { return json!({ "capability": null, "attempts": 0 }) };
        let file = self.lab.cx.st.dir.join("external-systems/outbound").join(format!("{system}.yaml"));
        let wiring: Value = std::fs::read(file).ok().and_then(|b| serde_yaml::from_slice(&b).ok()).unwrap_or(Value::Null);
        let name = wiring["calls"].as_object().into_iter().flatten().find(|(_, c)| c["path"] == last.path.as_str()).map(|(k, _)| k.clone());
        json!({ "capability": name, "attempts": calls.iter().filter(|c| c.path == last.path).count() })
    }

    async fn steps(&mut self, scenario: &Value) -> Vec<Record> {
        let mut out = Vec::new();
        for s in scenario["steps"].as_array().into_iter().flatten() {
            if let Some(p) = text(s, "post") {
                let a = self.post(s).await;
                capture(&mut self.caps, s, &a.body);
                out.push((s.clone(), format!("POST {p}"), a.status, a.body));
                continue;
            }
            let p = text(s, "get").unwrap_or("").to_string();
            let min = s["min_rows"].as_u64().unwrap_or(1) as usize;
            let limit = Duration::from_secs_f64(s["poll_timeout"].as_f64().unwrap_or(45.0));
            if s["poll"] == true {
                self.lab.caught_up(15).await;
            }
            let start = Instant::now();
            let mut last = None;
            // Enough rows can still be the rows before the step ahead: a polled answer counts when it comes twice.
            let (status, body) = loop {
                let now = self.get(&p).await;
                let there = rows_of(&now.1).is_some_and(|r| r.len() >= min) && last.as_ref() == Some(&now);
                if s["poll"] != true || there || start.elapsed() >= limit {
                    break now;
                }
                last = Some(now);
                tokio::time::sleep(Duration::from_secs(1)).await;
            };
            capture(&mut self.caps, s, &body);
            out.push((s.clone(), format!("GET {p}"), status, body));
        }
        out.iter().map(|(s, e, status, body)| self.record(s, e, true, *status, body)).collect()
    }

    async fn read_all(&self, points: &[Value]) -> Vec<Record> {
        let mut out = Vec::new();
        for c in points {
            let p = text(c, "get").unwrap_or("");
            let (status, body) = self.get(p).await;
            out.push(self.record(c, &format!("GET {p}"), false, status, &body));
        }
        out
    }

    async fn checkpoints(&mut self, scenario: &Value, problems: &mut Vec<String>) -> Vec<Record> {
        let points = scenario["checkpoints"].as_array().cloned().unwrap_or_default();
        if !points.iter().any(|c| c.get("post").is_some()) {
            let start = Instant::now();
            let mut last = self.read_all(&points).await;
            let mut since = Instant::now();
            while start.elapsed() < Duration::from_secs(90) {
                tokio::time::sleep(Duration::from_secs(1)).await;
                let now = self.read_all(&points).await;
                if now.iter().map(|r| (r.status, &r.body)).eq(last.iter().map(|r| (r.status, &r.body))) {
                    let empty = now.iter().any(|r| rows_of(&r.body).is_some_and(Vec::is_empty));
                    if !empty || since.elapsed() > Duration::from_secs(2) {
                        return now;
                    }
                } else {
                    since = Instant::now();
                }
                last = now;
            }
            problems.push("the checkpoints did not become stable within 90 s".into());
            return last;
        }
        let mut out = Vec::new();
        for c in &points {
            let name = text(c, "name").unwrap_or("").to_string();
            if let Some(p) = text(c, "post") {
                let a = self.post(c).await;
                capture(&mut self.caps, c, &a.body);
                if c["expect"].as_u64().is_some_and(|e| e != a.status as u64) {
                    problems.push(format!("checkpoint {name}: expected {}, saw {}", c["expect"], a.show()));
                }
                out.push(self.record(c, &format!("POST {p}"), false, a.status, &a.body));
                continue;
            }
            let p = text(c, "get").unwrap_or("");
            let met = |body: &Value| {
                let rows = rows_of(body);
                let named = |n: &str| rows.is_some_and(|l| l.iter().any(|r| text(r, "event").is_some_and(|e| e.rsplit('.').next().unwrap_or("").replace('_', "-") == n)));
                text(c, "contains").is_none_or(named) && c["count"].as_u64().is_none_or(|n| rows.is_some_and(|l| l.len() as u64 == n)) && c.get("expect").filter(|e| e.is_object()).is_none_or(|e| e == body)
            };
            let start = Instant::now();
            let (status, body) = loop {
                let (status, body) = self.get(p).await;
                if met(&body) || start.elapsed() > Duration::from_secs(90) {
                    break (status, body);
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            };
            if !met(&body) {
                problems.push(format!("checkpoint {name}: expected {}{}{}, saw {}", c["contains"], c["count"], c["expect"], brief(&body.to_string(), 200)));
            }
            out.push(self.record(c, &format!("GET {p}"), false, status, &body));
        }
        out
    }
}

/// The paths of the queries whose model declares a sort: the order of their rows is part of the answer.
fn sorted_queries(model: &std::path::Path) -> Result<BTreeSet<String>> {
    use serde::Deserialize as _;
    let mut out = BTreeSet::new();
    for e in std::fs::read_dir(model)? {
        for doc in serde_yaml::Deserializer::from_str(&std::fs::read_to_string(e?.path())?) {
            let Ok(v) = Value::deserialize(doc) else { continue };
            if v["kind"] == "query" && v.pointer("/parameters/properties/sort").is_some() {
                out.insert(format!("{}/{}", v["scope"]["boundedContext"].as_str().unwrap_or(""), v["name"].as_str().unwrap_or("")));
            }
        }
    }
    Ok(out)
}

fn golden_records(v: &Value) -> Vec<Record> {
    let part = |list: &str, name: &str, step: bool| {
        v[list].as_array().into_iter().flatten().map(|r| Record { step, key: format!("{}#{}", text(r, "endpoint").unwrap_or(""), text(r, name).unwrap_or("")), status: r["status"].as_u64().unwrap_or(0) as u16, body: r["body"].clone() }).collect::<Vec<_>>()
    };
    let mut out = part("steps", "step", true);
    out.extend(part("checkpoints", "checkpoint", false));
    out
}

// blueprint-test: P1001-5.golden-answers-match
pub async fn answers_match(lab: &Lab<'_>) -> Result<Outcome> {
    let app = lab.cx.app;
    let scenario: Value = serde_yaml::from_str(&lab.family_file(&format!("conformance/scenarios/{app}.yaml"))?)?;
    let golden = golden_records(&serde_json::from_str(&lab.family_file(&format!("conformance/golden/{app}.observations.json"))?)?);
    let registry: Value = serde_yaml::from_str(&lab.family_file("conformance/registry.yaml")?)?;
    if !scenario["targets"].as_array().is_some_and(|l| l.iter().any(|t| t == lab.target)) {
        return Ok(skip("the scenario does not name this target"));
    }
    lab.fresh().await?;
    if let Some(m) = lab.cx.mock {
        m.lock().unwrap().calls.clear();
    }
    lab.mock(Behaviour::FirstFails);
    let inbound = std::fs::read_dir(lab.cx.st.dir.join("external-systems/inbound")).ok().into_iter().flatten().flatten().find_map(|e| std::fs::read(e.path()).ok()).and_then(|b| serde_yaml::from_slice::<Value>(&b).ok()).unwrap_or(Value::Null);
    let signature = inbound["routes"].as_object().and_then(|r| r.values().next()).and_then(|r| r["token"]["header"].as_str()).unwrap_or("X-Signature").to_string();
    let mut problems = Vec::new();
    let mut r = Runner { lab, caps: Captures::new(), sorted: sorted_queries(&lab.cx.st.dir.join("model"))?, signature };
    let mut got = r.steps(&scenario).await;
    got.extend(r.checkpoints(&scenario, &mut problems).await);
    lab.mock(Behaviour::Normal);
    let all = compare(&golden, &got, registry["divergences"].as_array().map(Vec::as_slice).unwrap_or_default(), lab.target);
    let info = vec![format!("{} records compared, {} masked differences", golden.len(), all.iter().filter(|d| d.masked).count())];
    problems.extend(all.iter().filter(|d| !d.masked).map(|d| format!("{} {}: expected {}, saw {}", d.record, d.field, brief(&d.golden, 200), brief(&d.got, 200))));
    Ok(verdict(problems, info))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cases(suite: &str) -> Option<(Value, Vec<Value>)> {
        let p = std::env::current_dir().ok()?.parent()?.join(format!("esdm-extensions/blueprint/vectors/{suite}.json"));
        let v: Value = serde_json::from_slice(&std::fs::read(p).ok()?).unwrap();
        Some((v["data"].clone(), v["cases"].as_array().cloned().unwrap_or_default()))
    }

    fn captures(v: &Value) -> Captures {
        serde_json::from_value(v.clone()).unwrap()
    }

    #[test]
    fn the_capture_vectors_hold() {
        for c in cases("runner-capture").into_iter().flat_map(|x| x.1) {
            let mut caps = captures(&c["input"]["captures"]);
            capture(&mut caps, &c["input"]["step"], &c["input"]["answer"]);
            assert_eq!(json!(caps), c["expect"]["value"], "{}", c["id"]);
        }
    }

    #[test]
    fn the_normalize_vectors_hold() {
        for c in cases("runner-normalize").into_iter().flat_map(|x| x.1) {
            let i = &c["input"];
            let got = normalize(i["endpoint"].as_str().unwrap(), i["sorted"] == true, &captures(&i["captures"]), &i["body"]);
            assert_eq!(got, c["expect"]["value"], "{}", c["id"]);
        }
    }

    #[test]
    fn the_compare_vectors_hold() {
        let Some((data, all)) = cases("runner-compare") else { return };
        let records = |v: &Value| -> Vec<Record> { v.as_array().unwrap().iter().map(|r| Record { step: r["kind"] == "step", key: r["key"].as_str().unwrap().into(), status: r["status"].as_u64().unwrap() as u16, body: r["body"].clone() }).collect() };
        for c in all {
            let i = &c["input"];
            let got = compare(&records(&i["golden"]), &records(&i["got"]), data["registry"].as_array().unwrap(), i["target"].as_str().unwrap());
            let mut want: Vec<String> = c["expect"]["value"]["divergences"].as_array().unwrap().iter().map(canonical).collect();
            let mut have: Vec<String> = got.iter().map(|d| canonical(&json!({ "record": d.record, "field": d.field, "golden": d.golden, "got": d.got, "masked": d.masked }))).collect();
            want.sort();
            have.sort();
            assert_eq!(have, want, "{}", c["id"]);
            assert_eq!(got.iter().all(|d| d.masked), c["expect"]["value"]["passed"], "{}", c["id"]);
        }
    }

    #[test]
    fn a_number_is_compared_by_its_json_text() {
        let record = |body: &str| Record { step: true, key: "k".into(), status: 200, body: serde_json::from_str(body).unwrap() };
        for (golden, got) in [("10", "10.0"), ("100", "1e2"), ("10", "\"10\"")] {
            assert_eq!(compare(&[record(golden)], &[record(got)], &[], "nimbus-esdb").len(), 1, "{golden} against {got}");
        }
        assert!(compare(&[record("10")], &[record("10")], &[], "nimbus-esdb").is_empty());
    }

    #[test]
    fn only_a_known_name_is_filled_in() {
        let caps = Captures::from([("T1".to_string(), "x".to_string())]);
        assert_eq!(fill("a?id=$T1&b", &caps), "a?id=x&b");
        assert_eq!(fill("bad$.~:@ü", &caps), "bad$.~:@ü");
    }
}
