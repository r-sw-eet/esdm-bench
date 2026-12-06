//! orders: a web shop. Most orders are paid in full and shipped; some are cancelled before or
//! after a short payment, and the state machine and the FEEL guard refuse what a shop refuses.

use super::{money, person};
use crate::apps::todo::lookup;
use crate::prng::Rng;
use crate::workload::*;
use serde_json::{json, Value};
use std::collections::BTreeMap;

struct Order {
    key: String,
    customer: String,
    total: f64,
    paid: Option<f64>,
    status: &'static str,
}

impl Order {
    fn row(&self) -> Value {
        let mut row = json!({ "id": format!("${}", self.key), "customerName": self.customer, "total": self.total, "status": self.status });
        if let Some(p) = self.paid {
            row["paidAmount"] = json!(p);
        }
        row
    }
}

pub fn generate(scale: f64, seed: u64) -> Draft {
    let root = Rng::new(seed).fork("orders");
    let mut rng = root.fork("orders");
    let n = scaled(3000, scale);
    let mut tl = Timeline::default();
    let mut orders = Vec::new();
    let mut t = 0.0;
    for i in 1..=n {
        t += rng.exp(1.0);
        let key = format!("order-{i}");
        let id = format!("${key}");
        let customer = person(&mut rng).0;
        let total = money(&mut rng, 140.0, 0.6);
        let mut o = Order { key: key.clone(), customer, total, paid: None, status: "placed" };
        tl.push(t, &key, "place-order", "orders/place-order", json!({ "customerName": o.customer, "total": o.total }), 200).capture = Some(key.clone());
        let mut at = t + rng.exp(15.0);
        let x = rng.f64();
        if x < 0.78 {
            // Paid in full, shipped a little later; a double click on "pay" is refused.
            tl.push(at, &key, "pay-order", "orders/pay-order", json!({ "id": id, "paidAmount": o.total }), 200);
            o.paid = Some(o.total);
            o.status = "paid";
            if rng.chance(0.03) {
                tl.push(at + 0.5, &key, "pay-order", "orders/pay-order", json!({ "id": id, "paidAmount": o.total }), 409);
            }
            at += rng.exp(40.0);
            if rng.chance(0.95) {
                tl.push(at, &key, "ship-order", "orders/ship-order", json!({ "id": id }), 200);
                o.status = "shipped";
                if rng.chance(0.02) {
                    tl.push(at + rng.exp(20.0), &key, "pay-order", "orders/pay-order", json!({ "id": id, "paidAmount": 1 }), 409);
                }
            }
        } else if x < 0.84 {
            // Short payment: the guard paidAmount >= total refuses the shipment, the shop cancels.
            let part = ((o.total * (0.3 + 0.6 * rng.f64())) * 100.0).floor() / 100.0;
            tl.push(at, &key, "pay-order", "orders/pay-order", json!({ "id": id, "paidAmount": part }), 200);
            o.paid = Some(part);
            at += rng.exp(10.0);
            tl.push(at, &key, "ship-order", "orders/ship-order", json!({ "id": id }), 409);
            at += rng.exp(30.0);
            tl.push(at, &key, "cancel-order", "orders/cancel-order", json!({ "id": id }), 200);
            o.status = "cancelled";
        } else if x < 0.92 {
            tl.push(at, &key, "cancel-order", "orders/cancel-order", json!({ "id": id }), 200);
            o.status = "cancelled";
            if rng.chance(0.25) {
                tl.push(at + rng.exp(10.0), &key, "pay-order", "orders/pay-order", json!({ "id": id, "paidAmount": o.total }), 409);
            }
        } else if x < 0.97 {
            // The warehouse tries to ship before the money is in.
            tl.push(at, &key, "ship-order", "orders/ship-order", json!({ "id": id }), 409);
            at += rng.exp(20.0);
            tl.push(at, &key, "pay-order", "orders/pay-order", json!({ "id": id, "paidAmount": o.total }), 200);
            o.paid = Some(o.total);
            at += rng.exp(20.0);
            tl.push(at, &key, "ship-order", "orders/ship-order", json!({ "id": id }), 200);
            o.status = "shipped";
        }
        if rng.chance(0.003) {
            tl.push(at + 1.0, "unknown", "cancel-order", "orders/cancel-order", json!({ "id": UNKNOWN_ID }), 409);
        }
        orders.push(o);
    }

    let mut checks = vec![Check::Query {
        name: "orders".into(),
        query: "orders/list-orders".into(),
        page_size: Some(200),
        total: Some(orders.len() as u64),
        total_min: None,
        total_max: None,
        rows: orders.iter().map(Order::row).collect(),
        optional_ids: vec![],
        exact: true,
        converge: true,
        key: id_key(),
    }];
    let mut srng = root.fork("samples");
    for _ in 0..10.min(orders.len()) {
        let o = srng.pick(&orders);
        checks.push(lookup(&format!("get-{}", o.key), &format!("orders/get-order?id=${}", o.key), vec![o.row()]));
    }

    let mut qrng = root.fork("queries");
    let pages = (orders.len() as u64).div_ceil(50).max(1);
    let mut queries = Vec::new();
    for _ in 0..read_count(scale) {
        let x = qrng.f64();
        queries.push(if x < 0.3 {
            Query { kind: "list-page".into(), path: format!("orders/list-orders?page={}", 1 + qrng.below(pages.min(5))), expect: 200 }
        } else if x < 0.4 {
            Query { kind: "list-deep-page".into(), path: format!("orders/list-orders?page={}", 1 + qrng.below(pages)), expect: 200 }
        } else if x < 0.88 {
            let o = qrng.pick(&orders);
            Query { kind: "lookup-hit".into(), path: format!("orders/get-order?id=${}", o.key), expect: 200 }
        } else if x < 0.96 {
            Query { kind: "lookup-miss".into(), path: format!("orders/get-order?id={UNKNOWN_ID}"), expect: 200 }
        } else {
            Query { kind: "bad-parameter".into(), path: "orders/list-orders?pageSize=500".into(), expect: 400 }
        });
    }

    Draft {
        description: format!("{n} shop orders: 78% paid in full and mostly shipped, 6% short-paid (ship refused by the FEEL guard, then cancelled), 8% cancelled unpaid, 5% ship-before-pay refusals, double payments refused."),
        entities: BTreeMap::from([("orders".into(), n)]),
        commands: tl.finish(),
        queries,
        checks,
        observers: Default::default(),
    }
}
