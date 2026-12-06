//! todo: a team task list. Tasks arrive over the day and are renamed, ticked off, sometimes
//! re-opened and deleted; a stale browser tab now and then edits a task that is already gone.

use super::{person, zero_or};
use crate::prng::Rng;
use crate::workload::*;
use serde_json::{json, Value};
use std::collections::BTreeMap;

const VERBS: &[&str] = &[
    "Angebot für", "Rechnung an", "Rückruf bei", "Termin mit", "Unterlagen für", "Wartung bei", "Lieferschein für",
    "Prüfbericht für", "Reklamation von", "Mahnung an", "Muster an", "Zeichnung von",
];
const OBJECTS: &[&str] = &[
    "Müller Drehteile", "Schäfer Stanztechnik", "Kötter Werkzeugbau", "Hüsken Federnwerk", "Jäger Metallbau",
    "Böhm Kunststofftechnik", "Krüger Logistik", "Göbel Elektro", "Weiß & Söhne", "Brüggemann Haustechnik",
    "Stadtwerke Lüdenbracht", "Sparkasse Olda", "TÜV Süd", "IHK Siegal", "Finanzamt Isenrath",
];
const SUFFIXES: &[&str] = &["", "", "", " erstellen", " vorbereiten", " klären", " prüfen", " bis Freitag", " (dringend)", " nachfassen"];

struct Task {
    key: String,
    title: String,
    completed: bool,
    deleted: bool,
}

fn title(rng: &mut Rng) -> String {
    format!("{} {}{}", rng.pick(VERBS), rng.pick(OBJECTS), rng.pick(SUFFIXES))
}

pub fn generate(scale: f64, seed: u64) -> Draft {
    let root = Rng::new(seed).fork("todo");
    let mut rng = root.fork("tasks");
    let n = scaled(3000, scale);
    let mut tl = Timeline::default();
    let mut tasks = Vec::new();
    let mut t = 0.0;
    for i in 1..=n {
        t += rng.exp(1.0);
        let key = format!("task-{i}");
        let mut task = Task { key: key.clone(), title: title(&mut rng), completed: false, deleted: false };
        tl.push(t, &key, "add-task", "tasks/add-task", json!({ "title": task.title }), 200).capture = Some(key.clone());
        let id = format!("${key}");
        let mut at = t;
        // A third of the tasks get reworded once or twice.
        for _ in 0..zero_or(&mut rng, 0.35, 2) {
            at += rng.exp(25.0);
            task.title = format!("{} - {}", task.title, person(&mut rng).0);
            tl.push(at, &key, "rename-task", "tasks/rename-task", json!({ "id": id, "title": task.title }), 200);
        }
        if rng.chance(0.62) {
            at += rng.exp(60.0);
            task.completed = true;
            tl.push(at, &key, "set-completion", "tasks/set-completion", json!({ "id": id, "completed": true }), 200);
            if rng.chance(0.06) {
                at += rng.exp(20.0);
                task.completed = false;
                tl.push(at, &key, "set-completion", "tasks/set-completion", json!({ "id": id, "completed": false }), 200);
            }
        }
        if rng.chance(0.15) {
            at += rng.exp(80.0);
            task.deleted = true;
            tl.push(at, &key, "delete-task", "tasks/delete-task", json!({ "id": id }), 200);
            // A stale tab still shows the task: its edit is refused by the lifecycle.
            if rng.chance(0.12) {
                at += rng.exp(10.0);
                tl.push(at, &key, "rename-task", "tasks/rename-task", json!({ "id": id, "title": "noch offen?" }), 409);
            }
            if rng.chance(0.05) {
                at += rng.exp(10.0);
                tl.push(at, &key, "delete-task", "tasks/delete-task", json!({ "id": id }), 409);
            }
        }
        if rng.chance(0.003) {
            tl.push(at + 1.0, "unknown", "rename-task", "tasks/rename-task", json!({ "id": UNKNOWN_ID, "title": "verwaist" }), 409);
        }
        tasks.push(task);
    }

    let live: Vec<&Task> = tasks.iter().filter(|t| !t.deleted).collect();
    let gone: Vec<&Task> = tasks.iter().filter(|t| t.deleted).collect();
    let mut checks = vec![
        Check::Query {
            name: "tasks".into(),
            query: "tasks/list-tasks".into(),
            page_size: Some(200),
            total: Some(live.len() as u64),
            total_min: None,
            total_max: None,
            rows: live.iter().map(|t| json!({ "id": format!("${}", t.key), "title": t.title, "completed": t.completed })).collect(),
            optional_ids: vec![],
            exact: true,
            converge: true,
            key: id_key(),
        },
        Check::Query {
            name: "deleted-tasks".into(),
            query: "tasks/list-deleted-tasks".into(),
            page_size: Some(200),
            total: Some(gone.len() as u64),
            total_min: None,
            total_max: None,
            rows: gone.iter().map(|t| json!({ "id": format!("${}", t.key), "title": t.title })).collect(),
            optional_ids: vec![],
            exact: true,
            converge: true,
            key: id_key(),
        },
    ];
    let mut srng = root.fork("samples");
    for _ in 0..10.min(tasks.len()) {
        let t = srng.pick(&tasks);
        let items: Vec<Value> = if t.deleted { vec![] } else { vec![json!({ "id": format!("${}", t.key), "title": t.title, "completed": t.completed })] };
        checks.push(lookup(&format!("get-{}", t.key), &format!("tasks/get-task?id=${}", t.key), items));
    }

    let mut qrng = root.fork("queries");
    let pages = (live.len() as u64).div_ceil(50).max(1);
    let mut queries = Vec::new();
    for _ in 0..read_count(scale) {
        let x = qrng.f64();
        let q = if x < 0.35 {
            Query { kind: "list-page".into(), path: format!("tasks/list-tasks?page={}", 1 + qrng.below(pages.min(5))), expect: 200 }
        } else if x < 0.45 {
            Query { kind: "list-deep-page".into(), path: format!("tasks/list-tasks?page={}", 1 + qrng.below(pages)), expect: 200 }
        } else if x < 0.50 {
            Query { kind: "list-bulk".into(), path: "tasks/list-tasks?pageSize=200".into(), expect: 200 }
        } else if x < 0.85 {
            let t = qrng.pick(&tasks);
            Query { kind: "lookup-hit".into(), path: format!("tasks/get-task?id=${}", t.key), expect: 200 }
        } else if x < 0.92 {
            Query { kind: "lookup-miss".into(), path: format!("tasks/get-task?id={UNKNOWN_ID}"), expect: 200 }
        } else {
            Query { kind: "list-deleted".into(), path: "tasks/list-deleted-tasks".into(), expect: 200 }
        };
        queries.push(q);
    }

    Draft {
        description: format!("{n} tasks of a team list: created over time, a third reworded, 62% completed (some re-opened), 15% deleted; stale-tab edits of deleted tasks are refused (409)."),
        entities: BTreeMap::from([("tasks".into(), n)]),
        commands: tl.finish(),
        queries,
        checks,
        observers: Default::default(),
    }
}

pub fn lookup(name: &str, query: &str, items: Vec<Value>) -> Check {
    let total = items.len() as u64;
    Check::Query {
        name: name.into(),
        query: query.into(),
        page_size: None,
        total: Some(total),
        total_min: None,
        total_max: None,
        rows: items,
        optional_ids: vec![],
        exact: true,
        converge: false,
        key: id_key(),
    }
}
