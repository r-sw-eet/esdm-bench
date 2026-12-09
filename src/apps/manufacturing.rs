//! manufacturing: a contract manufacturer's website takes requests (RFQs); a policy drafts a quote
//! for each with a quantity above 0, sales prices, sends and closes them. The guards decide as in the model:
//! send needs `contains(product, "c")`, accept needs a date in the future, a tag and enough value.

use super::{mailbox, money, person};
use crate::apps::todo::lookup;
use crate::prng::Rng;
use crate::workload::*;
use serde_json::{json, Value};
use std::collections::BTreeMap;

const PRODUCTS: &[&str] = &[
    "Flanschplatte S235", "Drehteil Ø 40 aus 1.4301", "Frästeil Aluminium eloxiert", "Zahnrad Modul 2", "Lagerbuchse CuSn8",
    "Schweißbaugruppe Rahmen", "Stanzteil Kontaktfeder", "Druckfeder 2,5 x 18", "Gussgehäuse GJL-250", "Welle gehärtet und geschliffen",
    "Blechhaube pulverbeschichtet", "Spritzgussgehäuse PA6", "Kettenrad 1/2 Zoll", "Hydraulikblock", "Sechskantschraube M12 Sonderlänge",
    "Vorrichtung für Bohrbild", "Distanzring", "Gewindestange M8", "Messingfitting", "Kühlkörper Strangpressprofil",
];
const TAGS: &[&str] = &["rush", "series", "prototype", "repeat-order", "export", "first-article"];

struct Quote {
    key: String,
    req: String,
    customer: String,
    product: String,
    quantity: i64,
    tags: Vec<String>,
    amount: Option<f64>,
    valid_until: Option<String>,
    status: &'static str,
}

impl Quote {
    fn row(&self) -> Value {
        let mut row = json!({
            "id": format!("${}", self.key), "requestId": format!("${}", self.req), "customerName": self.customer,
            "product": self.product, "quantity": self.quantity, "tags": self.tags, "currency": "EUR", "status": self.status,
        });
        if let (Some(a), Some(v)) = (self.amount, &self.valid_until) {
            row["amount"] = json!(a);
            row["validUntil"] = json!(v);
        }
        row
    }

    fn accept_guard(&self) -> bool {
        let future = self.valid_until.as_deref().is_some_and(|v| v >= "2030-01-01");
        let amount = self.amount.unwrap_or(0.0);
        let value_ok = if self.quantity > 1 { amount * self.quantity as f64 >= 5000.0 } else { amount >= 99999.0 };
        future && !self.tags.is_empty() && value_ok
    }
}

/// Keeps `amount * quantity` clear of the guard's 5000, where float and decimal arithmetic could disagree.
fn away_from_threshold(unit: f64, quantity: i64) -> f64 {
    if quantity > 1 && (unit * quantity as f64 - 5000.0).abs() < 1.0 {
        ((unit + 1.0) * 100.0).round() / 100.0
    } else {
        unit
    }
}

pub fn generate(scale: f64, seed: u64) -> Draft {
    let root = Rng::new(seed).fork("manufacturing");
    let mut rng = root.fork("requests");
    let n = scaled(400, scale);
    let mut tl = Timeline::default();
    let mut requests = Vec::new();
    let mut quotes = Vec::new();
    let mut unquoted = Vec::new();
    let mut t = 0.0;
    for i in 1..=n {
        t += rng.exp(1.0);
        let req = format!("req-{i}");
        let (customer, first, last) = person(&mut rng);
        let email = mailbox(&first, &last, &mut rng);
        let product = rng.pick(PRODUCTS).to_string();
        // A mistyped form sends quantity 0.
        let quantity = if rng.chance(0.02) { 0 } else { *rng.pick(&[1, 2, 5, 10, 25, 50, 100, 250, 500, 1000, 2500, 5000]) };
        let mut tags: Vec<String> = Vec::new();
        if !rng.chance(0.15) {
            for _ in 0..rng.range(1, 2) {
                let tag = rng.pick(TAGS).to_string();
                if !tags.contains(&tag) {
                    tags.push(tag);
                }
            }
        }
        tl.push(t, &req, "submit-request", "intake/submit-request", json!({
            "customerName": customer, "customerEmail": email, "product": product, "quantity": quantity, "tags": tags,
        }), 200)
        .capture = Some(req.clone());
        let mut withdrawn = false;
        if rng.chance(0.10) {
            withdrawn = true;
            tl.push(t + rng.exp(50.0), &req, "withdraw-request", "intake/withdraw-request", json!({ "id": format!("${req}") }), 200);
        }
        requests.push((req.clone(), customer.clone(), email, product.clone(), quantity, withdrawn));

        if quantity <= 0 {
            unquoted.push(format!("${req}"));
            continue;
        }
        let key = format!("quote-{i}");
        let id = format!("${key}");
        let mut q = Quote { key: key.clone(), req: req.clone(), customer, product, quantity, tags, amount: None, valid_until: None, status: "drafted" };
        let capture = Resolve::new("quoting/list-quotes", 200, "requestId", &format!("${req}"), Some(&key));
        let mut at = t + 2.0 + rng.exp(20.0);
        let x = rng.f64();
        let mut first = true;
        let mut push = |tl: &mut Timeline, at: f64, kind: &str, body: Value, expect: u16| {
            let c = tl.push(at, &key, kind, &format!("quoting/{kind}"), body, expect);
            if first {
                c.resolve = Some(capture.clone());
                first = false;
            }
        };
        if x < 0.10 {
            // Still waiting for a price: no command learns the policy's id, so an await does.
            tl.push(at, &key, "await-quote", "", Value::Null, 0).resolve = Some(capture.clone());
            quotes.push(q);
            continue;
        }
        let unit = away_from_threshold(money(&mut rng, if quantity > 1 { 9000.0 / quantity as f64 + 3.0 } else { 1800.0 }, 0.5), quantity);
        let expired = rng.chance(0.10);
        let valid_until = if expired { format!("2025-{:02}-{:02}", rng.range(1, 12), rng.range(1, 28)) } else { format!("{}-{:02}-{:02}", rng.range(2031, 2034), rng.range(1, 12), rng.range(1, 28)) };
        push(&mut tl, at, "price-quote", json!({ "id": id, "amount": unit, "currency": "EUR", "validUntil": valid_until }), 200);
        q.amount = Some(unit);
        q.valid_until = Some(valid_until);
        if x < 0.20 {
            quotes.push(q);
            continue; // priced, not sent yet
        }
        at += rng.exp(10.0);
        if !q.product.contains('c') {
            tl.push(at, &key, "send-quote", "quoting/send-quote", json!({ "id": id }), 409);
            quotes.push(q);
            continue;
        }
        // Sales corrects the price before sending now and then: price-quote admits drafted and sent.
        if rng.chance(0.15) {
            let corrected = away_from_threshold((unit * 0.95 * 100.0).round() / 100.0, quantity);
            tl.push(at, &key, "price-quote", "quoting/price-quote", json!({ "id": id, "amount": corrected, "currency": "EUR", "validUntil": q.valid_until }), 200);
            q.amount = Some(corrected);
            at += 0.5;
        }
        tl.push(at, &key, "send-quote", "quoting/send-quote", json!({ "id": id }), 200);
        q.status = "sent";
        at += rng.exp(60.0);
        let y = rng.f64();
        if y < 0.55 {
            if q.accept_guard() {
                tl.push(at, &key, "accept-quote", "quoting/accept-quote", json!({ "id": id }), 200);
                q.status = "accepted";
                if rng.chance(0.03) {
                    tl.push(at + 2.0, &key, "price-quote", "quoting/price-quote", json!({ "id": id, "amount": unit, "currency": "EUR", "validUntil": q.valid_until }), 409);
                }
            } else {
                tl.push(at, &key, "accept-quote", "quoting/accept-quote", json!({ "id": id }), 409);
                at += rng.exp(20.0);
                tl.push(at, &key, "reject-quote", "quoting/reject-quote", json!({ "id": id }), 200);
                q.status = "rejected";
            }
        } else if y < 0.90 {
            tl.push(at, &key, "reject-quote", "quoting/reject-quote", json!({ "id": id }), 200);
            q.status = "rejected";
            if rng.chance(0.05) {
                tl.push(at + 1.0, &key, "accept-quote", "quoting/accept-quote", json!({ "id": id }), 409);
            }
        }
        quotes.push(q);
    }

    let open: Vec<_> = requests.iter().filter(|r| !r.5).collect();
    let mut checks = vec![
        Check::Query {
            name: "requests".into(),
            query: "intake/list-requests".into(),
            page_size: Some(200),
            total: Some(open.len() as u64),
            total_min: None,
            total_max: None,
            rows: open
                .iter()
                .map(|r| json!({ "id": format!("${}", r.0), "customerName": r.1, "customerEmail": r.2, "product": r.3, "quantity": r.4 }))
                .collect(),
            optional_ids: vec![],
            exact: true,
            converge: true,
            key: id_key(),
        },
        Check::Query {
            name: "quotes".into(),
            query: "quoting/list-quotes".into(),
            page_size: Some(200),
            total: Some(quotes.len() as u64),
            total_min: None,
            total_max: None,
            rows: quotes.iter().map(Quote::row).collect(),
            optional_ids: vec![],
            exact: true,
            converge: true,
            key: id_key(),
        },
    ];
    if !unquoted.is_empty() {
        checks.push(Check::Never {
            name: "no-quote-for-quantity-0".into(),
            query: "quoting/list-quotes".into(),
            page_size: 200,
            field: "requestId".into(),
            values: unquoted.clone(),
            why: "the constraint `quantity > 0` of the policy draft-quote-on-request is not enforced (blueprint R9-4)".into(),
        });
    }
    let mut srng = root.fork("samples");
    for _ in 0..8.min(quotes.len()) {
        let q = srng.pick(&quotes);
        checks.push(lookup(&format!("get-{}", q.key), &format!("quoting/get-quote?id=${}", q.key), vec![q.row()]));
    }

    let mut qrng = root.fork("queries");
    let mut queries = Vec::new();
    for _ in 0..read_count(scale) {
        let x = qrng.f64();
        queries.push(if x < 0.25 {
            Query { kind: "list-quotes".into(), path: "quoting/list-quotes".into(), expect: 200 }
        } else if x < 0.4 {
            Query { kind: "list-requests".into(), path: "intake/list-requests".into(), expect: 200 }
        } else if x < 0.9 && !quotes.is_empty() {
            let q = qrng.pick(&quotes);
            Query { kind: "lookup-hit".into(), path: format!("quoting/get-quote?id=${}", q.key), expect: 200 }
        } else {
            Query { kind: "lookup-miss".into(), path: format!("quoting/get-quote?id={UNKNOWN_ID}"), expect: 200 }
        });
    }

    Draft {
        description: format!("{n} requests (RFQs) with realistic products, quantities and tags; the policy drafts {} quotes (none for the {} requests with quantity 0), which are priced, sent and accepted or rejected; send and accept refusals follow the model's FEEL guards.", quotes.len(), unquoted.len()),
        entities: BTreeMap::from([("requests".into(), n), ("quotes".into(), quotes.len() as u64)]),
        commands: tl.finish(),
        queries,
        checks,
        observers: Default::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quote_rows(d: &Draft) -> Vec<String> {
        let Some(Check::Query { rows, .. }) = d.checks.iter().find(|c| c.name() == "quotes") else { panic!("no quotes check") };
        rows.iter().map(|r| r["id"].as_str().unwrap().trim_start_matches('$').to_string()).collect()
    }

    #[test]
    fn every_expected_quote_id_is_captured() {
        let d = generate(0.25, 1);
        let captured: std::collections::BTreeSet<_> = d.commands.iter().filter_map(|c| c.resolve.as_ref()?.capture.clone()).collect();
        let missing: Vec<_> = quote_rows(&d).into_iter().filter(|k| !captured.contains(k)).collect();
        assert!(missing.is_empty(), "no command captures {missing:?}");
    }

    #[test]
    fn a_request_with_quantity_zero_gets_no_quote_and_nothing_waits_for_one() {
        let d = generate(0.25, 1);
        let zero: Vec<String> = d.commands.iter().filter(|c| c.kind == "submit-request" && c.body["quantity"] == 0).map(|c| format!("${}", c.capture.as_ref().unwrap())).collect();
        assert!(!zero.is_empty(), "the seed should hold a quantity-0 request");
        assert_eq!(quote_rows(&d).len() + zero.len(), d.entities["requests"] as usize);
        assert!(!d.commands.iter().filter_map(|c| c.resolve.as_ref()).any(|r| zero.contains(&r.match_value)));
        assert!(d.checks.iter().any(|c| matches!(c, Check::Never { values, .. } if *values == zero)));
    }
}
