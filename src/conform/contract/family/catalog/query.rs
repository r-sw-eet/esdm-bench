//! Query parameters and rows (0008).

use super::super::*;
use super::lab::{Found, Lab};

const LIST: &str = "tasks/list-tasks";

/// Sixty tasks, `Aufgabe 1` to `Aufgabe 60`, added one after the other to an empty list.
pub async fn sixty_tasks(lab: &Lab<'_>) -> Result<()> {
    if lab.at("sixty tasks") {
        return Ok(());
    }
    lab.shared().await?;
    if lab.get(LIST).await.body["total"] != 0 {
        lab.spoiled();
        lab.shared().await?;
    }
    for i in 1..=60 {
        let a = lab.post("tasks/add-task", json!({ "title": format!("Aufgabe {i}") })).await;
        if !a.ok() {
            bail!("add-task answered {}", a.show());
        }
    }
    if wait_total(&lab.cx, LIST, |n| n >= 60, Duration::from_secs(60)).await != Some(60) {
        bail!("the list does not hold 60 tasks within 60 s");
    }
    lab.leave_at("sixty tasks");
    Ok(())
}

// blueprint-test: P0008-3.query-without-annotations-pages-by-50
pub async fn pages_by_50(lab: &Lab<'_>) -> Result<Outcome> {
    let mut f = Found::default();
    sixty_tasks(lab).await?;
    for (q, rows) in [("", 50), ("?pageSize=200", 60), ("?page=2", 10)] {
        let a = lab.get(&format!("{LIST}{q}")).await;
        f.want(a.status == 200 && a.items().len() == rows && a.body["total"] == 60, &format!("GET /{LIST}{q}"), &format!("200 with {rows} items and total 60"), format!("{} with {} items and total {}", a.status, a.items().len(), a.body["total"]));
    }
    let a = lab.get(&format!("{LIST}?pageSize=201")).await;
    f.want(a.status == 400 && a.code() == "INVALID_PARAMETER" && a.body["details"]["parameter"] == "pageSize", &format!("GET /{LIST}?pageSize=201"), "400 INVALID_PARAMETER for pageSize", a.show());
    lab.keep();
    f.done()
}

// blueprint-test: P0008-5.one-row-query-answers-the-envelope
pub async fn one_row(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let t = lab.post("tasks/add-task", json!({ "title": "eine" })).await;
    if f.setup("add-task", &t) {
        let id = t.id();
        let want = json!({ "items": [{ "id": id, "title": "eine", "completed": false }], "total": 1 });
        let path = format!("tasks/get-task?id={id}");
        let a = lab.until(60, async || Some(lab.get(&path).await).filter(|a| a.status == 200 && !a.items().is_empty())).await;
        let a = match a {
            Some(a) => a,
            None => lab.get(&path).await,
        };
        f.same("status for the task", 200, a.status);
        f.eq("GET /tasks/get-task of the task", want, &a.body);
        let a = lab.get("tasks/get-task?id=gone").await;
        f.want(a.status == 200 && a.body == json!({ "items": [], "total": 0 }), "GET /tasks/get-task?id=gone", "200 {items: [], total: 0}", a.show());
    }
    f.done()
}

fn company(slug: &str) -> Value {
    json!({ "slug": slug, "name": format!("Firma {slug}"), "district": "ML", "branchCodes": ["28.41"], "listedOn": "2026-03-01" })
}

// blueprint-test: P0008-5.page-beyond-64-bits-is-empty
pub async fn page_beyond_64_bits(lab: &Lab<'_>) -> Result<Outcome> {
    lab.fresh().await?;
    let mut f = Found::default();
    for i in 0..3 {
        f.setup("list-company", &lab.post("listing/list-company", company(&format!("f{i}"))).await);
    }
    wait_total(&lab.cx, "listing/find-companies", |n| n >= 3, Duration::from_secs(60)).await;
    let a = lab.get("listing/find-companies?page=99999999999999999999").await;
    f.want(a.status == 200 && a.body["items"] == json!([]) && a.body["total"] == 3, "page 99999999999999999999", "200 {items: [], total: 3}", a.show());
    lab.keep();
    f.done()
}

// blueprint-test: P0008-5.catalog-has-the-parameter-details
pub async fn parameter_details(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let cat = lab.get("_dev/catalog").await;
    let param = |query: &str, name: &str| {
        let all = cat.body["contexts"].as_array().into_iter().flatten().flat_map(|c| c["queries"].as_array().into_iter().flatten());
        all.filter(|q| q["name"] == query).flat_map(|q| q["params"].as_array().into_iter().flatten()).find(|p| p["name"] == name).cloned().unwrap_or(Value::Null)
    };
    for (query, name, want) in [
        ("find-companies", "sort", json!({ "type": "string", "required": false, "default": "name", "enum": ["name", "-listedOn"] })),
        ("find-companies", "pageSize", json!({ "type": "integer", "default": 15, "maximum": 50 })),
        ("get-company-by-slug", "slug", json!({ "required": true })),
    ] {
        let p = param(query, name);
        let good = want.as_object().into_iter().flatten().all(|(k, v)| &p[k] == v || (k == "required" && v == false && p.is_object() && p.get(k).is_none()));
        f.want(good, &format!("parameter {name} of {query}"), &want.to_string(), &p);
    }
    f.done()
}

// blueprint-test: S3-rows.answers-hold-declared-columns-only
pub async fn declared_columns_only(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let word = format!("Zahnrad{}", lab.tag());
    let a = lab
        .post("listing/list-company", json!({ "slug": word.to_lowercase(), "name": word, "city": "Isenrath", "district": "ML", "branchCodes": ["28.41"], "branchTitles": ["Getriebe"], "description": "Getriebe und Wellen", "lat": 51.37, "lng": -12.31, "listedOn": "2026-03-01" }))
        .await;
    if !f.setup("list-company", &a) {
        return f.done();
    }
    let full = ["id", "slug", "name", "city", "district", "branchCodes", "branchTitles", "description", "lat", "lng", "listedOn"];
    let tuned = ["id", "name", "city", "branchTitles", "description"];
    for (path, columns) in [("listing/find-companies".to_string(), &full[..]), (format!("listing/find-companies?q={word}"), &full[..]), (format!("listing/find-companies-tuned?q={word}"), &tuned[..])] {
        let row = lab.until(60, async || lab.get(&path).await.items().into_iter().find(|r| r["id"] == a.id().as_str())).await.map(|r| crate::client::camel_keys(&r));
        let keys: BTreeSet<String> = row.as_ref().and_then(Value::as_object).map(|o| o.keys().cloned().collect()).unwrap_or_default();
        f.same(&format!("columns of the row in /{path}"), columns.iter().map(|c| c.to_string()).collect::<BTreeSet<_>>(), keys);
    }
    f.done()
}

// blueprint-test: R10-23.parameter-name-is-plain-text
pub async fn plain_parameter_names(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    for name in ["__proto__", "constructor", "branch[]", "branch[$ne]", "branch.x", "$where", ""] {
        let path = format!("listing/find-companies?{}=x", crate::workload::enc(name));
        let a = lab.get(&path).await;
        let good = a.status == 400 && a.error() == "INVALID_INPUT" && a.code() == "UNKNOWN_PARAMETER" && a.body["details"]["query"] == "find-companies" && a.body["details"]["parameter"] == name;
        f.want(good, &format!("GET /{path}"), &format!("400 UNKNOWN_PARAMETER with the parameter `{name}`"), a.show());
    }
    f.done()
}
