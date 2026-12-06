//! external-systems: companies list themselves (each listing sends a welcome mail through the
//! outbound mail system), and the payment provider calls back when a membership payment settles.
//! Providers retry: a few webhooks arrive twice (answered 200 without a second command), and a
//! few arrive with a wrong signature (401), as from a misconfigured proxy.

use crate::data::{slugify, LAST_NAMES};
use crate::prng::Rng;
use crate::workload::*;
use serde_json::json;
use std::collections::BTreeMap;

const STEMS: &[&str] = &["Fräsen", "Drehteile", "Werkzeugbau", "Stanztechnik", "Gießerei", "Metallbau", "Elektro", "Haustechnik", "Logistik"];
const AMOUNTS: &[i64] = &[4900, 9900, 14900, 24900];

pub fn generate(scale: f64, seed: u64) -> Draft {
    let root = Rng::new(seed).fork("external-systems");
    let mut rng = root.fork("companies");
    let n = scaled(1000, scale);
    let mut tl = Timeline::default();
    let mut tokens = Vec::new();
    let mut t = 0.0;
    for i in 1..=n {
        t += rng.exp(1.0);
        let id = format!("com-{i}");
        let name = format!("{} {} GmbH", rng.pick(LAST_NAMES), rng.pick(STEMS));
        let email = format!("info-{i}@{}.de", slugify(&name));
        let c = tl.push(t, &id, "list-company", "listing/list-company", json!({ "id": id, "name": name, "email": email }), 200);
        c.track = Some(Track::Outbound { system: "postbox".into(), token: email.clone() });
        tokens.push(email);
        // A double-submitted listing form: the second create of the same id is refused.
        if rng.chance(0.01) {
            tl.push(t + 0.2, &id, "list-company", "listing/list-company", json!({ "id": id, "name": name, "email": format!("x{i}@dup.test") }), 409);
        }
        let pay = format!("pay-{i:05}");
        let at = t + rng.exp(30.0);
        let body = json!({ "paymentId": pay, "amount": *rng.pick(AMOUNTS) });
        if rng.chance(0.01) {
            tl.push(at - 0.1, &pay, "webhook-bad-signature", "hooks/psp/payment-settled", body.clone(), 401).sign = Some(Sign { header: "X-Signature".into(), valid: false });
        }
        tl.push(at, &pay, "webhook-settled", "hooks/psp/payment-settled", body.clone(), 200).sign = Some(Sign { header: "X-Signature".into(), valid: true });
        if rng.chance(0.03) {
            tl.push(at + rng.exp(5.0), &pay, "webhook-redelivered", "hooks/psp/payment-settled", body, 200).sign = Some(Sign { header: "X-Signature".into(), valid: true });
        }
    }

    let checks = vec![
        Check::Mock { name: "welcome-mails".into(), system: "postbox".into(), tokens, min_calls: 0, converge: true },
        Check::Events { name: "event-window".into(), aggregates: vec!["company".into(), "payment".into()], unique_per_aggregate: vec!["payment".into()] },
    ];

    Draft {
        description: format!("{n} company listings, each sending one welcome mail through the outbound mock, and {n} signed payment webhooks; 3% redelivered (200, no second command), 1% with a bad signature (401), 1% double-submitted listings (409)."),
        entities: BTreeMap::from([("companies".into(), n), ("payments".into(), n)]),
        commands: tl.finish(),
        queries: vec![],
        checks,
        observers: Default::default(),
    }
}
