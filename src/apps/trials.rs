//! trials: accounts start a trial; most paid trials end without a subscription and the process
//! manager's timer (3 s in the model) moves them to the free plan. Some subscribe in time, some
//! click "subscribe" twice (refused), some downgrade later and click that twice (refused).

use crate::prng::Rng;
use crate::workload::*;
use serde_json::json;
use std::collections::BTreeMap;

const PAID_PLANS: &[(&str, f64)] = &[("pro", 60.0), ("team", 30.0), ("business", 10.0)];

pub fn generate(scale: f64, seed: u64) -> Draft {
    let root = Rng::new(seed).fork("trials");
    let mut rng = root.fork("accounts");
    let n = scaled(1000, scale);
    let mut tl = Timeline::default();
    let mut accounts = Vec::new();
    let mut moves_must = Vec::new();
    let mut moves_may = Vec::new();
    let mut t = 0.0;
    for i in 1..=n {
        t += rng.exp(1.0);
        let key = format!("acct-{i}");
        let id = format!("${key}");
        let paid = rng.chance(0.75);
        let plan = if paid { rng.pick_weighted(PAID_PLANS, |p| p.1).0 } else { "free" };
        let c = tl.push(t, &key, "start-trial", "billing/start-trial", json!({ "plan": plan, "paid": paid }), 200);
        c.capture = Some(key.clone());
        if !paid {
            accounts.push(json!({ "id": id, "plan": "free" }));
            continue;
        }
        if rng.chance(0.4) {
            // Subscribes during the trial: a few commands later, well inside the timer.
            let at = t + 0.5 + rng.f64() * 2.0;
            let chosen = rng.pick_weighted(PAID_PLANS, |p| p.1).0;
            tl.push(at, &key, "subscribe", "billing/subscribe", json!({ "id": id, "plan": chosen }), 200);
            // A slow target may let the timer win; the account then moves first and subscribes from free.
            moves_may.push(id.clone());
            let mut final_plan = chosen;
            if rng.chance(0.03) {
                tl.push(at + 0.3, &key, "subscribe", "billing/subscribe", json!({ "id": id, "plan": chosen }), 409);
            }
            if rng.chance(0.05) {
                let later = at + rng.exp(n as f64 / 3.0);
                tl.push(later, &key, "move-to-free-plan", "billing/move-to-free-plan", json!({ "id": id }), 200);
                final_plan = "free";
                moves_may.pop();
                moves_must.push(id.clone());
                if rng.chance(0.3) {
                    tl.push(later + 0.5, &key, "move-to-free-plan", "billing/move-to-free-plan", json!({ "id": id }), 409);
                }
            }
            accounts.push(json!({ "id": id, "plan": final_plan }));
        } else {
            c_track(&mut tl, &key);
            moves_must.push(id.clone());
            accounts.push(json!({ "id": id, "plan": "free" }));
        }
    }
    let commands = tl.finish();

    let checks = vec![
        Check::Query {
            name: "accounts".into(),
            query: "billing/list-accounts".into(),
            page_size: Some(200),
            total: Some(accounts.len() as u64),
            total_min: None,
            total_max: None,
            rows: accounts.clone(),
            optional_ids: vec![],
            exact: true,
            converge: true,
            key: id_key(),
        },
        Check::Query {
            name: "free-plan-moves".into(),
            query: "billing/list-free-plan-moves".into(),
            page_size: Some(200),
            total: None,
            total_min: Some(moves_must.len() as u64),
            total_max: Some((moves_must.len() + moves_may.len()) as u64),
            rows: moves_must.iter().map(|id| json!({ "id": id })).collect(),
            optional_ids: moves_may,
            exact: true,
            converge: false,
            key: id_key(),
        },
    ];

    let mut q = root.fork("queries");
    let pages = (accounts.len() as u64).div_ceil(50).max(1);
    let mut queries = Vec::new();
    for _ in 0..read_count(scale) {
        let x = q.f64();
        queries.push(if x < 0.6 {
            Query { kind: "accounts-page".into(), path: format!("billing/list-accounts?page={}", 1 + q.below(pages)), expect: 200 }
        } else if x < 0.75 {
            Query { kind: "accounts-bulk".into(), path: "billing/list-accounts?pageSize=200".into(), expect: 200 }
        } else {
            Query { kind: "moves-page".into(), path: format!("billing/list-free-plan-moves?page={}", 1 + q.below(pages.div_ceil(2).max(1))), expect: 200 }
        });
    }

    Draft {
        description: format!("{n} trials: 75% of a paid plan; 40% of those subscribe in time, the rest are moved to the free plan by the process manager's timer; double subscribes and double downgrades are refused."),
        entities: BTreeMap::from([("accounts".into(), n)]),
        commands,
        queries,
        checks,
        observers: Observers { timer_query: Some("billing/list-free-plan-moves".into()), timer_page_size: Some(200), ..Default::default() },
    }
}

/// The last pushed command (the start of a paid trial nobody subscribes) carries the timer to watch.
fn c_track(tl: &mut Timeline, key: &str) {
    tl.track_last(Track::Timer { id: format!("${key}"), after_ms: 3000, due: None });
}
