//! users: sign-ups with one current user per e-mail address (proposal 0007). People forget they
//! have an account and sign up again (refused), accounts are removed and the address is taken
//! again later. Every command of one address shares an ordering key, so the boundary decides
//! the same way on every run.

use super::{mailbox, person};
use crate::prng::Rng;
use crate::workload::*;
use serde_json::json;
use std::collections::{BTreeMap, HashSet};

pub fn generate(scale: f64, seed: u64) -> Draft {
    let root = Rng::new(seed).fork("users");
    let mut rng = root.fork("people");
    let n = scaled(10000, scale);
    let mut tl = Timeline::default();
    let mut rows = Vec::new();
    let mut emails = HashSet::new();
    let mut t = 0.0;
    let mut users = 0u64;
    for i in 1..=n {
        t += rng.exp(1.0);
        let (name, first, last) = person(&mut rng);
        let mut email = mailbox(&first, &last, &mut rng);
        while !emails.insert(email.clone()) {
            let (local, domain) = email.split_once('@').unwrap();
            email = format!("{local}{}@{domain}", rng.range(1, 99));
        }
        let key = format!("email:{email}");
        let user = format!("user-{i}");
        tl.push(t, &key, "register-user", "identity/register-user", json!({ "email": email, "name": name }), 200).capture = Some(user.clone());
        users += 1;
        let mut at = t;
        if rng.chance(0.03) {
            at += rng.exp(200.0);
            tl.push(at, &key, "register-user", "identity/register-user", json!({ "email": email, "name": format!("{first} {}", last.to_uppercase()) }), 409);
        }
        let mut status = "active";
        if rng.chance(0.08) {
            at += rng.exp(400.0);
            tl.push(at, &key, "remove-user", "identity/remove-user", json!({ "id": format!("${user}") }), 200);
            status = "removed";
            if rng.chance(0.05) {
                tl.push(at + 0.5, &key, "remove-user", "identity/remove-user", json!({ "id": format!("${user}") }), 409);
            }
            if rng.chance(0.30) {
                at += rng.exp(300.0);
                let again = format!("user-{i}-again");
                let name2 = format!("{first} {last}");
                tl.push(at, &key, "register-user", "identity/register-user", json!({ "email": email, "name": name2 }), 200).capture = Some(again.clone());
                users += 1;
                rows.push(json!({ "id": format!("${again}"), "email": email, "name": name2, "status": "active" }));
                if rng.chance(0.2) {
                    tl.push(at + rng.exp(50.0), &key, "register-user", "identity/register-user", json!({ "email": email, "name": name2 }), 409);
                }
            }
        }
        // A removed user leaves the list, as the golden shows.
        if status == "active" {
            rows.push(json!({ "id": format!("${user}"), "email": email, "name": name, "status": status }));
        }
    }

    let listed = rows.len() as u64;
    let checks = vec![Check::Query {
        name: "users".into(),
        query: "identity/list-users".into(),
        page_size: Some(200),
        total: Some(listed),
        total_min: None,
        total_max: None,
        rows,
        optional_ids: vec![],
        exact: true,
        converge: true,
        key: id_key(),
    }];
    let mut q = root.fork("queries");
    let pages = listed.div_ceil(50).max(1);
    let mut queries = Vec::new();
    for _ in 0..read_count(scale) {
        let x = q.f64();
        queries.push(if x < 0.6 {
            Query { kind: "list-page".into(), path: format!("identity/list-users?page={}", 1 + q.below(pages.min(5))), expect: 200 }
        } else if x < 0.85 {
            Query { kind: "list-deep-page".into(), path: format!("identity/list-users?page={}", 1 + q.below(pages)), expect: 200 }
        } else if x < 0.98 {
            Query { kind: "list-bulk".into(), path: format!("identity/list-users?pageSize=200&page={}", 1 + q.below(listed.div_ceil(200).max(1))), expect: 200 }
        } else {
            Query { kind: "bad-parameter".into(), path: "identity/list-users?page=0".into(), expect: 400 }
        });
    }

    Draft {
        description: format!("{n} sign-ups with German names and mailboxes; 3% sign up twice (refused by the e-mail boundary), 8% are removed, 30% of those addresses are taken again later."),
        entities: BTreeMap::from([("people".into(), n), ("users".into(), users)]),
        commands: tl.finish(),
        queries,
        checks,
        observers: Default::default(),
    }
}
