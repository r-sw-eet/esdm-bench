//! Correctness after a run: the read side must hold the workload's expected end state, so a fast
//! but wrong target cannot win.

use crate::client::{items, Api};
use crate::mock::Shared;
use crate::workload::Check;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CheckResult {
    pub name: String,
    pub pass: bool,
    pub detail: String,
}

fn num(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok()))
}

/// Expected fields must match; extra fields in the actual row are ignored.
pub fn matches(expected: &Value, actual: &Value) -> bool {
    match (expected, actual) {
        (Value::Number(_), _) => match (num(expected), num(actual)) {
            (Some(a), Some(b)) => (a - b).abs() < 1e-6,
            _ => false,
        },
        (Value::Object(e), Value::Object(a)) => e.iter().all(|(k, v)| a.get(k).is_some_and(|x| matches(v, x))),
        (Value::Array(e), Value::Array(a)) => {
            if e.len() != a.len() {
                return false;
            }
            if e.iter().zip(a).all(|(x, y)| matches(x, y)) {
                return true;
            }
            // Arrays of plain values compare as sets: a store may keep another order.
            let key = |v: &Value| v.to_string();
            let mut es: Vec<String> = e.iter().map(key).collect();
            let mut as_: Vec<String> = a.iter().map(key).collect();
            es.sort();
            as_.sort();
            es == as_
        }
        _ => expected == actual,
    }
}

fn row_key(row: &Value, key: &[String]) -> String {
    key.iter().map(|k| row.get(k).map(|v| v.as_str().map(String::from).unwrap_or_else(|| v.to_string())).unwrap_or_default()).collect::<Vec<_>>().join("|")
}

fn total_ok(t: Option<u64>, total: Option<u64>, min: Option<u64>, max: Option<u64>) -> Result<(), String> {
    let Some(t) = t else {
        return if total.is_none() && min.is_none() && max.is_none() { Ok(()) } else { Err("answer has no total".into()) };
    };
    if total.is_some_and(|x| x != t) {
        return Err(format!("total {t}, expected {}", total.unwrap()));
    }
    if min.is_some_and(|x| t < x) {
        return Err(format!("total {t}, expected at least {}", min.unwrap()));
    }
    if max.is_some_and(|x| t > x) {
        return Err(format!("total {t}, expected at most {}", max.unwrap()));
    }
    Ok(())
}

/// Cheap probe for catch-up: only the totals and the mock counts.
pub async fn converged(api: &Api, checks: &[Check], mock: Option<&Shared>) -> bool {
    for c in checks {
        match c {
            Check::Query { query, total, total_min, total_max, converge: true, .. } => {
                let Ok(q) = api.resolve_path(query) else { return false };
                let q = if q.contains("pageSize=") { q } else { format!("{q}{}pageSize=1", if q.contains('?') { '&' } else { '?' }) };
                let Ok(a) = api.get(&q).await else { return false };
                if a.status != 200 || total_ok(a.body.get("total").and_then(Value::as_u64), *total, *total_min, *total_max).is_err() {
                    return false;
                }
            }
            Check::Mock { converge: true, .. } if !mock_ok(c, mock).0 => return false,
            _ => {}
        }
    }
    true
}

fn mock_ok(c: &Check, mock: Option<&Shared>) -> (bool, String) {
    let Check::Mock { system, tokens, min_calls, .. } = c else { return (true, String::new()) };
    let Some(m) = mock else { return (false, "no mock running".into()) };
    let s = m.lock().unwrap();
    let missing: Vec<&String> = tokens.iter().filter(|t| !s.delivered.contains_key(*t)).collect();
    let ok = s.counts.get(system).map(|c| c.1).unwrap_or(0);
    let pass = missing.is_empty() && ok >= *min_calls;
    let detail = format!(
        "{system}: {ok} calls answered 2xx (need {min_calls}), {} of {} tokens delivered{}",
        tokens.len() - missing.len(),
        tokens.len(),
        if missing.is_empty() { String::new() } else { format!(", missing e.g. {}", missing.iter().take(3).map(|s| s.as_str()).collect::<Vec<_>>().join(", ")) }
    );
    (pass, detail)
}

pub async fn verify(api: &Api, checks: &[Check], mock: Option<&Shared>) -> Vec<CheckResult> {
    let mut out = Vec::new();
    for c in checks {
        let (pass, detail) = match c {
            Check::Query { query, page_size, total, total_min, total_max, rows, optional_ids, exact, key, .. } => {
                check_query(api, query, *page_size, (*total, *total_min, *total_max), rows, optional_ids, *exact, key).await
            }
            Check::Never { query, page_size, field, values, why, .. } => check_never(api, query, *page_size, field, values, why).await,
            Check::Mock { .. } => mock_ok(c, mock),
            Check::Events { aggregates, unique_per_aggregate, .. } => check_events(api, aggregates, unique_per_aggregate).await,
        };
        out.push(CheckResult { name: c.name().to_string(), pass, detail });
    }
    out
}

#[allow(clippy::too_many_arguments)]
async fn check_query(api: &Api, query: &str, page_size: Option<u32>, totals: (Option<u64>, Option<u64>, Option<u64>), rows: &[Value], optional: &[String], exact: bool, key: &[String]) -> (bool, String) {
    let q = match api.resolve_path(query) {
        Ok(q) => q,
        Err(name) => return (false, format!("no id captured for ${name}")),
    };
    let (actual, total) = match page_size {
        Some(ps) => match api.scan(&q, ps).await {
            Ok(x) => x,
            Err(e) => return (false, e.to_string()),
        },
        None => match api.get(&q).await {
            Ok(a) if a.status == 200 => (items(&a.body), a.body.get("total").and_then(Value::as_u64)),
            Ok(a) => return (false, format!("status {}: {}", a.status, a.raw.chars().take(200).collect::<String>())),
            Err(e) => return (false, e.to_string()),
        },
    };
    let mut problems = Vec::new();
    if let Err(e) = total_ok(total, totals.0, totals.1, totals.2) {
        problems.push(e);
    }
    let by_key: HashMap<String, &Value> = actual.iter().map(|r| (row_key(r, key), r)).collect();
    let mut expected_keys = HashSet::new();
    let mut missing = 0;
    let mut wrong = 0;
    for row in rows {
        let row = match api.resolve_value(row) {
            Ok(r) => r,
            Err(name) => {
                missing += 1;
                if problems.len() < 6 {
                    problems.push(format!("no id captured for ${name}"));
                }
                continue;
            }
        };
        let k = row_key(&row, key);
        expected_keys.insert(k.clone());
        match by_key.get(&k) {
            None => {
                missing += 1;
                if problems.len() < 6 {
                    problems.push(format!("row {k} missing"));
                }
            }
            Some(a) if !matches(&row, a) => {
                wrong += 1;
                if problems.len() < 6 {
                    problems.push(format!("row {k}: expected {} got {}", row, a.to_string().chars().take(300).collect::<String>()));
                }
            }
            _ => {}
        }
    }
    if exact {
        for o in optional {
            if let Ok(v) = api.resolve_str(o) {
                expected_keys.insert(v);
            }
        }
        let extra: Vec<&String> = by_key.keys().filter(|k| !expected_keys.contains(*k)).collect();
        if !extra.is_empty() {
            problems.push(format!("{} unexpected rows, e.g. {}", extra.len(), extra.iter().take(3).map(|s| s.as_str()).collect::<Vec<_>>().join(", ")));
        }
    }
    let summary = format!("{} rows read, {} expected compared, {missing} missing, {wrong} differing", actual.len(), rows.len());
    if problems.is_empty() {
        (true, summary)
    } else {
        (false, format!("{summary}; {}", problems.join("; ")))
    }
}

async fn check_never(api: &Api, query: &str, page_size: u32, field: &str, values: &[String], why: &str) -> (bool, String) {
    let Ok(values) = values.iter().map(|v| api.resolve_str(v)).collect::<Result<HashSet<_>, _>>() else {
        return (false, format!("not every {field} was captured"));
    };
    match api.scan(query, page_size).await {
        Ok((rows, _)) => never_ok(&rows, field, &values, why),
        Err(e) => (false, e.to_string()),
    }
}

fn never_ok(rows: &[Value], field: &str, values: &HashSet<String>, why: &str) -> (bool, String) {
    let bad: Vec<&Value> = rows.iter().filter(|r| r[field].as_str().is_some_and(|v| values.contains(v))).collect();
    match bad.first() {
        None => (true, format!("{} rows read, none for the {} values of {field}", rows.len(), values.len())),
        Some(r) => (false, format!("{} of {} rows must not exist: {why}; e.g. {r}", bad.len(), values.len())),
    }
}

async fn check_events(api: &Api, aggregates: &[String], unique: &[String]) -> (bool, String) {
    let a = match api.get("_dev/events").await {
        Ok(a) if a.status == 200 => a,
        Ok(a) => return (false, format!("status {}", a.status)),
        Err(e) => return (false, e.to_string()),
    };
    let rows = items(&a.body);
    let mut problems = Vec::new();
    let mut seen = HashSet::new();
    for r in &rows {
        let agg = r.get("aggregate").and_then(Value::as_str).unwrap_or("").to_lowercase();
        let agg = agg.rsplit(['.', '/']).next().unwrap_or("").to_string();
        if !aggregates.contains(&agg) {
            problems.push(format!("unexpected aggregate {agg}"));
        }
        let id = r.get("aggregate_id").or_else(|| r.get("aggregateId")).map(|v| v.to_string()).unwrap_or_default();
        if unique.contains(&agg) && !seen.insert(format!("{agg}|{id}")) {
            problems.push(format!("{agg} {id} has two events in the window (a redelivered webhook dispatched twice?)"));
        }
    }
    problems.truncate(5);
    (problems.is_empty(), format!("{} events in the window{}", rows.len(), if problems.is_empty() { String::new() } else { format!("; {}", problems.join("; ")) }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn numbers_compare_by_value() {
        assert!(matches(&json!({"total": 129.9}), &json!({"total": 129.90000000001, "extra": 1})));
        assert!(!matches(&json!({"total": 129.9}), &json!({"total": 130})));
    }

    #[test]
    fn plain_arrays_compare_as_sets() {
        assert!(matches(&json!(["25.73", "28.41"]), &json!(["28.41", "25.73"])));
        assert!(!matches(&json!(["25.73"]), &json!(["25.73", "28.41"])));
    }

    #[test]
    fn a_row_that_must_not_exist_fails_with_its_rule() {
        let none = HashSet::from(["r2".to_string()]);
        assert!(never_ok(&[json!({"requestId": "r1"})], "requestId", &none, "rule").0);
        let (pass, why) = never_ok(&[json!({"requestId": "r1"}), json!({"requestId": "r2"})], "requestId", &none, "rule");
        assert!(!pass && why.starts_with("1 of 1 rows must not exist: rule"));
    }

    #[test]
    fn missing_field_fails() {
        assert!(!matches(&json!({"status": "paid"}), &json!({"id": "x"})));
    }
}
