//! Holds the workloads to the models: a value that a command schema does not allow is 400 since blueprint R10-3,
//! and then a run would measure refusals.

use crate::config::Config;
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;

/// Words this check can judge; a model that uses another one needs it here first.
const JUDGED: [&str; 17] = ["type", "enum", "const", "minimum", "maximum", "exclusiveMinimum", "exclusiveMaximum", "minLength", "maxLength", "minItems", "maxItems", "format", "items", "properties", "required", "default", "description"];

fn equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(x, y)| equal(x, y)),
        (Value::Object(x), Value::Object(y)) => x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| equal(v, w))),
        _ => a == b,
    }
}

fn is_type(name: &str, v: &Value) -> bool {
    match name {
        "string" => v.is_string(),
        "boolean" => v.is_boolean(),
        "null" => v.is_null(),
        "array" => v.is_array(),
        "object" => v.is_object(),
        "number" => v.is_number(),
        "integer" => v.as_f64().is_some_and(|n| n.fract() == 0.0),
        _ => false,
    }
}

fn is_day(t: &str) -> bool {
    let digits = t.len() == 10 && t.bytes().enumerate().all(|(i, b)| if i == 4 || i == 7 { b == b'-' } else { b.is_ascii_digit() });
    digits && !t.starts_with("0000") && chrono::NaiveDate::parse_from_str(t, "%Y-%m-%d").is_ok()
}

fn is_instant(t: &str) -> bool {
    let Some((day, rest)) = t.split_once('T') else { return false };
    let Some(zone) = rest.find(['Z', '+', '-']) else { return false };
    let (clock, zone) = rest.split_at(zone);
    let (clock, fraction) = clock.split_once('.').map(|(c, f)| (c, Some(f))).unwrap_or((clock, None));
    let two = |t: &str, max: u32| t.len() == 2 && t.bytes().all(|b| b.is_ascii_digit()) && t.parse::<u32>().is_ok_and(|n| n <= max);
    let parts: Vec<&str> = clock.split(':').collect();
    let clock_ok = parts.len() == 3 && two(parts[0], 23) && two(parts[1], 59) && two(parts[2], 59);
    let fraction_ok = fraction.is_none_or(|f| !f.is_empty() && f.bytes().all(|b| b.is_ascii_digit()));
    let zone_ok = zone == "Z" || zone[1..].split_once(':').is_some_and(|(h, m)| two(h, 23) && two(m, 59));
    let year = |t: &str| chrono::DateTime::parse_from_rfc3339(t).is_ok_and(|t| (1..=9999).contains(&chrono::Datelike::year(&t.to_utc())));
    is_day(day) && clock_ok && fraction_ok && zone_ok && year(t)
}

/// What the schema does not allow about a value: the path to it and the word it breaks.
fn breaks(schema: &Value, v: &Value, at: &str, out: &mut Vec<String>) {
    let Some(words) = schema.as_object() else { return };
    let mut bad = |word: &str| out.push(format!("{at} breaks {word} {}: {v}", schema[word]));
    let limit = |w: &str| schema[w].as_f64();
    if let Some(w) = words.keys().find(|w| !JUDGED.contains(&w.as_str())) {
        bad(w);
    }
    let types: Vec<&str> = schema["type"].as_array().map(|l| l.iter().filter_map(Value::as_str).collect()).unwrap_or_else(|| schema["type"].as_str().into_iter().collect());
    if !types.is_empty() && !types.iter().any(|t| is_type(t, v)) {
        return bad("type");
    }
    if schema["enum"].as_array().is_some_and(|l| !l.iter().any(|x| equal(x, v))) {
        bad("enum");
    }
    if words.get("const").is_some_and(|c| !equal(c, v)) {
        bad("const");
    }
    if let Some(n) = v.as_f64() {
        for (word, ok) in [("minimum", limit("minimum").is_none_or(|m| n >= m)), ("maximum", limit("maximum").is_none_or(|m| n <= m)), ("exclusiveMinimum", limit("exclusiveMinimum").is_none_or(|m| n > m)), ("exclusiveMaximum", limit("exclusiveMaximum").is_none_or(|m| n < m))] {
            if !ok {
                bad(word);
            }
        }
    }
    let size = v.as_str().map(|t| (t.chars().count(), "minLength", "maxLength")).or(v.as_array().map(|l| (l.len(), "minItems", "maxItems")));
    if let Some((n, min, max)) = size {
        for (word, ok) in [(min, limit(min).is_none_or(|m| n as f64 >= m)), (max, limit(max).is_none_or(|m| n as f64 <= m))] {
            if !ok {
                bad(word);
            }
        }
    }
    if let Some(t) = v.as_str() {
        if !match schema["format"].as_str() { Some("date") => is_day(t), Some("date-time") => is_instant(t), _ => true } {
            bad("format");
        }
    }
    for (i, x) in v.as_array().into_iter().flatten().enumerate() {
        breaks(&schema["items"], x, &format!("{at}/{i}"), out);
    }
    if let Some(o) = v.as_object() {
        for r in schema["required"].as_array().into_iter().flatten().filter_map(Value::as_str).filter(|r| !o.contains_key(*r)) {
            out.push(format!("{at}/{r} breaks required: it is missing"));
        }
        for (k, x) in o {
            breaks(&schema["properties"][k], x, &format!("{at}/{k}"), out);
        }
    }
}

fn documents(dir: &Path) -> Vec<Value> {
    let files = std::fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
    let texts = files.map(|f| std::fs::read_to_string(f.unwrap().path()).unwrap_or_default());
    texts.flat_map(|t| serde_yaml::Deserializer::from_str(&t).filter_map(|d| Value::deserialize(d).ok()).collect::<Vec<_>>()).collect()
}

/// A webhook route: the command it leads to, and for each field of the command the name in the body.
fn routes(dir: &Path) -> BTreeMap<String, (String, Vec<(String, String)>)> {
    let mut out = BTreeMap::new();
    for r in documents(dir).iter().flat_map(|d| d["routes"].as_object().into_iter().flatten()) {
        let names = r.1["payload"].as_str().unwrap().trim_matches(['{', '}', ' ']).split(',').map(|p| p.split_once(':').unwrap()).map(|(a, b)| (a.trim().into(), b.trim().into())).collect();
        out.insert(r.1["path"].as_str().unwrap().trim_start_matches('/').into(), (r.1["command"]["name"].as_str().unwrap().into(), names));
    }
    out
}

#[test]
fn every_command_of_a_workload_fits_its_schema() {
    let cfg = Config::load(Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap();
    for app in super::APPS {
        let a = cfg.app(app).unwrap();
        let commands: BTreeMap<String, Value> = documents(&cfg.workspace().join(&a.model)).into_iter().filter(|d| d["kind"] == "command").map(|d| (d["name"].as_str().unwrap().to_string(), d["data"].clone())).collect();
        let hooks = a.wiring.as_ref().map(|w| routes(&cfg.workspace().join(w).join("inbound"))).unwrap_or_default();
        for seed in [1, 2] {
            let w = super::generate(app, 0.25, seed).unwrap();
            let mut judged = 0;
            for c in w.commands.iter().filter(|c| !c.path.is_empty() && c.expect != 400) {
                let (name, body) = match hooks.get(&c.path) {
                    Some((name, fields)) => (name.as_str(), Value::Object(fields.iter().filter_map(|(to, from)| Some((to.clone(), c.body.get(from)?.clone()))).collect())),
                    None => (c.path.rsplit('/').next().unwrap(), c.body.clone()),
                };
                let schema = commands.get(name).unwrap_or_else(|| panic!("{app}: the model has no command {name}"));
                let mut wrong = Vec::new();
                breaks(schema, &body, "", &mut wrong);
                assert!(wrong.is_empty(), "{app}, seed {seed}, command {} {}: {}", c.seq, c.kind, wrong.join("; "));
                judged += 1;
            }
            assert!(judged > 100, "{app}: only {judged} commands judged");
        }
    }
}

/// The family's own cases for R10-3, so the judge above is right about the words it judges.
#[test]
fn the_judge_agrees_with_the_door_vectors() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../esdm-extensions/blueprint/vectors/door-value.json");
    let Ok(text) = std::fs::read(path) else { return };
    let v: Value = serde_json::from_slice(&text).unwrap();
    let (mut ran, mut wrong) = (0, Vec::new());
    for c in v["cases"].as_array().unwrap() {
        let schema = &c["input"]["schema"];
        if ["multipleOf", "uniqueItems", "pattern", "oneOf"].iter().any(|w| schema.get(w).is_some()) {
            continue;
        }
        let mut found = Vec::new();
        breaks(schema, &c["input"]["value"], "", &mut found);
        ran += 1;
        if found.is_empty() != c["expect"].get("error").is_none() {
            wrong.push(format!("{}: {found:?}", c["id"]));
        }
    }
    assert!(ran > 100 && wrong.is_empty(), "{ran} cases, wrong: {wrong:#?}");
}
