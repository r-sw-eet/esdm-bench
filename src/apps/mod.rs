//! One workload generator per app. A new app (such as `library`) plugs in with one module and one
//! line in `generate` below, plus its entry in bench.yaml.

pub mod companies;
pub mod external;
pub mod library;
pub mod manufacturing;
pub mod orders;
pub mod todo;
pub mod trials;
pub mod users;

use crate::data::{transliterate, FIRST_NAMES, LAST_NAMES, MAIL_DOMAINS};
use crate::prng::Rng;
use crate::workload::{Draft, Workload};
use anyhow::{bail, Result};

pub const APPS: &[&str] = &["todo", "orders", "manufacturing", "directory", "search", "users", "trials", "external-systems", "library"];

pub fn generate(app: &str, scale: f64, seed: u64) -> Result<Workload> {
    let draft: Draft = match app {
        "todo" => todo::generate(scale, seed),
        "orders" => orders::generate(scale, seed),
        "manufacturing" => manufacturing::generate(scale, seed),
        "directory" => companies::generate_directory(scale, seed),
        "search" => companies::generate_search(scale, seed),
        "users" => users::generate(scale, seed),
        "trials" => trials::generate(scale, seed),
        "external-systems" => external::generate(scale, seed),
        "library" => library::generate(scale, seed),
        other => bail!("no workload generator for app `{other}` (known: {})", APPS.join(", ")),
    };
    Ok(draft.finish(app, scale, seed))
}

/// (display name, first name, last name)
pub fn person(rng: &mut Rng) -> (String, String, String) {
    let first = rng.pick(FIRST_NAMES).to_string();
    let last = rng.pick(LAST_NAMES).to_string();
    (format!("{first} {last}"), first, last)
}

pub fn mailbox(first: &str, last: &str, rng: &mut Rng) -> String {
    let local = transliterate(&format!("{}.{}", first.to_lowercase(), last.to_lowercase())).replace([' ', '\''], "");
    let local: String = local.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == '-').collect();
    format!("{local}@{}", rng.pick(MAIL_DOMAINS))
}

/// With probability `p`, a count from 1 to `max`; otherwise 0.
pub fn zero_or(rng: &mut Rng, p: f64, max: i64) -> i64 {
    if rng.chance(p) {
        rng.range(1, max)
    } else {
        0
    }
}

/// A money amount with cents, roughly log-normal around `median`.
pub fn money(rng: &mut Rng, median: f64, spread: f64) -> f64 {
    let z: f64 = (0..6).map(|_| rng.f64()).sum::<f64>() - 3.0;
    let v = median * (spread * z).exp();
    (v * 100.0).round().max(1.0) / 100.0
}

/// A date-time of a command as the app stores and answers it: UTC with milliseconds (blueprint R10-10).
fn stored_instant(sent: &str) -> String {
    let t = chrono::DateTime::parse_from_rfc3339(sent).expect("a workload sends RFC 3339");
    t.to_utc().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

/// Reads that show a mixed-phase write has reached the read side, per write kind. Only
/// external-systems has none: it has no read side, its write-to-effect lag is the outbound lag.
pub fn probes(app: &str) -> Vec<crate::workload::Probe> {
    use crate::workload::Probe;
    const BY_ID: &[(&str, &str)] = &[("id", "{id}")];
    match app {
        "todo" => vec![
            Probe::new("add-task", "tasks/get-task?id={id}", BY_ID),
            Probe::new("rename-task", "tasks/get-task?id={body.id}", &[("title", "{body.title}")]),
            Probe::new("set-completion", "tasks/get-task?id={body.id}", &[("completed", "{body.completed}")]),
        ],
        "orders" => vec![
            Probe::new("place-order", "orders/get-order?id={id}", BY_ID),
            Probe::new("pay-order", "orders/get-order?id={body.id}", &[("status", "paid")]),
            Probe::new("ship-order", "orders/get-order?id={body.id}", &[("status", "shipped")]),
            Probe::new("cancel-order", "orders/get-order?id={body.id}", &[("status", "cancelled")]),
        ],
        // A list without a filter holds only its first page, so these probes page through it.
        "manufacturing" => vec![
            Probe::new("submit-request", "intake/list-requests", BY_ID).scanned(),
            Probe::new("price-quote", "quoting/get-quote?id={body.id}", &[("amount", "{body.amount}")]),
            Probe::new("accept-quote", "quoting/get-quote?id={body.id}", &[("status", "accepted")]),
            Probe::new("reject-quote", "quoting/get-quote?id={body.id}", &[("status", "rejected")]),
        ],
        "directory" => vec![Probe::new("list-company", "listing/get-company-by-slug?slug={body.slug}", BY_ID)],
        // No slug lookup: the company's full name finds it in its district; pages cap at 50.
        "search" => vec![Probe::new("list-company", "listing/find-companies?q={body.name}&districts={body.district}", BY_ID).scanned_by(50)],
        "library" => vec![Probe::new("check-out-copy", "circulation/list-loans?copyId={body.id}", &[("readerId", "{body.readerId}")])],
        "users" => vec![Probe::new("register-user", "identity/list-users", BY_ID).scanned()],
        "trials" => vec![
            Probe::new("start-trial", "billing/list-accounts", BY_ID).scanned(),
            Probe::new("subscribe", "billing/list-accounts", &[("id", "{body.id}"), ("plan", "{body.plan}")]).scanned(),
        ],
        _ => vec![],
    }
}

#[cfg(test)]
mod door;

#[cfg(test)]
mod probe_tests {
    use super::probes;
    use serde::Deserialize;
    use serde_json::{json, Value};

    /// Fills the app's probe for `kind` and checks the read row it should see, and one it should not.
    fn check(app: &str, kind: &str, id: Option<&str>, body: Value, query: &str, seen: Value, stale: Value) {
        let p = probes(app).into_iter().find(|p| p.kind == kind).unwrap_or_else(|| panic!("{app} has no {kind} probe"));
        let f = p.fill(id, &body).unwrap();
        assert_eq!(f.query, query, "{app}/{kind}");
        assert!(f.hit(&[stale.clone(), seen]), "{app}/{kind} misses the fresh row");
        assert!(!f.hit(&[stale]), "{app}/{kind} takes the stale row");
    }

    #[test]
    fn todo_probes() {
        check("todo", "add-task", Some("t1"), json!({"title": "x"}), "tasks/get-task?id=t1", json!({"id": "t1"}), json!({"id": "t0"}));
        check("todo", "rename-task", None, json!({"id": "t1", "title": "neu"}), "tasks/get-task?id=t1", json!({"id": "t1", "title": "neu"}), json!({"id": "t1", "title": "alt"}));
        check("todo", "set-completion", None, json!({"id": "t1", "completed": true}), "tasks/get-task?id=t1", json!({"id": "t1", "completed": true}), json!({"id": "t1", "completed": false}));
    }

    #[test]
    fn orders_probes() {
        check("orders", "place-order", Some("o1"), json!({}), "orders/get-order?id=o1", json!({"id": "o1"}), json!({"id": "o2"}));
        for (kind, status) in [("pay-order", "paid"), ("ship-order", "shipped"), ("cancel-order", "cancelled")] {
            check("orders", kind, None, json!({"id": "o1"}), "orders/get-order?id=o1", json!({"id": "o1", "status": status}), json!({"id": "o1", "status": "placed"}));
        }
    }

    #[test]
    fn manufacturing_probes() {
        check("manufacturing", "submit-request", Some("r1"), json!({}), "intake/list-requests", json!({"id": "r1"}), json!({"id": "r0"}));
        check("manufacturing", "price-quote", None, json!({"id": "q1", "amount": 5335.16}), "quoting/get-quote?id=q1", json!({"amount": 5335.16}), json!({"amount": null}));
        for (kind, status) in [("accept-quote", "accepted"), ("reject-quote", "rejected")] {
            check("manufacturing", kind, None, json!({"id": "q1"}), "quoting/get-quote?id=q1", json!({"status": status}), json!({"status": "sent"}));
        }
    }

    #[test]
    fn directory_search_and_library_probes() {
        check("directory", "list-company", Some("c1"), json!({"slug": "a-gmbh"}), "listing/get-company-by-slug?slug=a-gmbh", json!({"id": "c1"}), json!({"id": "c0"}));
        check("search", "list-company", Some("c1"), json!({"name": "A GmbH", "district": "LIP"}), "listing/find-companies?q=A%20GmbH&districts=LIP", json!({"id": "c1"}), json!({"id": "c0"}));
        check("library", "check-out-copy", None, json!({"id": "cp1", "readerId": "r2"}), "circulation/list-loans?copyId=cp1", json!({"readerId": "r2"}), json!({"readerId": "r1"}));
    }

    #[test]
    fn users_and_trials_probes_scan_their_lists() {
        check("users", "register-user", Some("u1"), json!({"email": "a@b.de"}), "identity/list-users", json!({"id": "u1"}), json!({"id": "u0"}));
        check("trials", "start-trial", Some("a1"), json!({"plan": "free"}), "billing/list-accounts", json!({"id": "a1"}), json!({"id": "a0"}));
        check("trials", "subscribe", None, json!({"id": "a1", "plan": "pro"}), "billing/list-accounts", json!({"id": "a1", "plan": "pro"}), json!({"id": "a1", "plan": "business"}));
        assert!(probes("users").iter().chain(probes("trials").iter()).all(|p| p.scan.is_some()));
    }

    #[test]
    fn a_probe_on_a_list_without_a_filter_pages_through_it() {
        for app in super::APPS {
            for p in probes(app).iter().filter(|p| !p.query.contains('?')) {
                assert!(p.scan.is_some(), "{app}/{}: an unfiltered list shows only its first page, later rows never match", p.kind);
            }
        }
    }

    /// The model's `pageSize` maximum for a query, or the 200 lists allow when it declares none.
    fn page_cap(cfg: &crate::config::Config, app: &str, query: &str) -> u64 {
        let name = query.split('?').next().unwrap().rsplit('/').next().unwrap();
        let dir = cfg.workspace().join(&cfg.app(app).unwrap().model);
        for entry in std::fs::read_dir(&dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())) {
            let text = std::fs::read_to_string(entry.unwrap().path()).unwrap_or_default();
            for doc in serde_yaml::Deserializer::from_str(&text) {
                let Ok(v) = serde_yaml::Value::deserialize(doc) else { continue };
                if v["kind"].as_str() == Some("query") && v["name"].as_str() == Some(name) {
                    return v["parameters"]["properties"]["pageSize"]["maximum"].as_u64().unwrap_or(200);
                }
            }
        }
        panic!("{app}: no query {name} in {}", dir.display())
    }

    #[test]
    fn a_scanned_probe_pages_within_the_models_page_size_cap() {
        let cfg = crate::config::Config::load(std::path::Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap();
        for app in super::APPS {
            for p in probes(app) {
                if let Some(size) = p.scan {
                    let cap = page_cap(&cfg, app, p.query);
                    assert!(u64::from(size) <= cap, "{app}/{}: pages of {size}, the model caps pageSize at {cap}", p.kind);
                }
                assert!(!p.query.contains("pageSize="), "{app}/{}: older rows fall out of one fixed page, scan it instead", p.kind);
            }
        }
    }

    #[test]
    fn every_app_with_a_read_side_has_a_probe() {
        for app in ["todo", "orders", "manufacturing", "directory", "search", "library", "users", "trials"] {
            assert!(!probes(app).is_empty(), "{app}");
        }
        assert!(probes("external-systems").is_empty());
    }
}
