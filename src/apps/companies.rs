//! directory and search: a regional B2B directory of about 20,000 companies in Südwestheide,
//! Rohm and Ostwestheide-Lisme. Listings arrive over years (listedOn grows with time), 5% are
//! renamed later (new legal form, new owner), and a stale admin link renames a company that is gone.

use crate::apps::todo::lookup;
use crate::data::{slugify, transliterate, Branch, Place, BRANCHES, LAST_NAMES, LEGAL_FORMS, PLACES};
use crate::prng::Rng;
use crate::workload::*;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};

pub struct Company {
    pub key: String,
    pub slug: String,
    pub name: String,
    pub place: &'static Place,
    pub branches: Vec<&'static Branch>,
    pub description: String,
    pub lat: f64,
    pub lng: f64,
    pub listed_on: String,
}

fn legal(rng: &mut Rng) -> &'static str {
    rng.pick_weighted(LEGAL_FORMS, |l| l.1).0
}

fn company_name(rng: &mut Rng, branch: &Branch, place: &Place) -> String {
    let stem = rng.pick(branch.stems);
    let last = rng.pick(LAST_NAMES);
    match rng.below(10) {
        0..=4 => format!("{last} {stem} {}", legal(rng)),
        5 => format!("{last} & {} {}", rng.pick(LAST_NAMES), legal(rng)),
        6 => format!("{stem} {} {}", place.town, legal(rng)),
        7 => format!("{last} & Söhne {stem}"),
        8 => format!("{}{} {stem} {}", &last[..last.char_indices().nth(1).map(|x| x.0).unwrap_or(1)], rng.pick(&["W", "K", "H", "M", "S"]), legal(rng)),
        _ => format!("{stem} {last}"),
    }
}

/// (time, company index, new name for a rename or None for the listing).
pub type ListingEvents = Vec<(f64, usize, Option<String>)>;

/// The full company population, shared by directory and search so both measure the same data.
pub fn population(scale: f64, seed: u64) -> (Vec<Company>, ListingEvents, Rng) {
    let root = Rng::new(seed).fork("companies");
    let mut rng = root.fork("population");
    let n = scaled(20000, scale);
    let mut slugs = HashSet::new();
    let mut out = Vec::with_capacity(n as usize);
    // Listings spread over 2019-01 to 2026-10, so listedOn grows with time like a real directory.
    let span_days = 2860.0;
    let mut t = 0.0;
    let mut events = Vec::new();
    for i in 0..n as usize {
        t += rng.exp(1.0);
        let place = rng.pick_weighted(PLACES, |p| p.weight);
        let main = rng.pick_weighted(BRANCHES, |b| b.weight);
        let mut branches = vec![main];
        if rng.chance(0.25) {
            let second = rng.pick_weighted(BRANCHES, |b| b.weight);
            if second.code != main.code {
                branches.push(second);
            }
        }
        let name = company_name(&mut rng, main, place);
        let mut slug = slugify(&format!("{name} {}", place.town));
        if !slugs.insert(slug.clone()) {
            let mut k = 2;
            while !slugs.insert(format!("{slug}-{k}")) {
                k += 1;
            }
            slug = format!("{slug}-{k}");
        }
        let mut description = rng.pick(main.phrases).to_string();
        if branches.len() > 1 {
            description.push_str(". ");
            description.push_str(rng.pick(branches[1].phrases));
        }
        if rng.chance(0.3) {
            description.push_str(rng.pick(&[". Zertifiziert nach DIN EN ISO 9001", ". Familienunternehmen in dritter Generation", ". Ausbildungsbetrieb", ". Lieferung europaweit"]));
        }
        let day = (t / n as f64 * span_days) as i64;
        out.push(Company {
            key: format!("co-{}", i + 1),
            slug,
            name,
            place,
            branches,
            description,
            lat: ((place.lat + (rng.f64() - 0.5) * 0.04) * 10000.0).round() / 10000.0,
            lng: ((place.lng + (rng.f64() - 0.5) * 0.06) * 10000.0).round() / 10000.0,
            listed_on: date_from_day(day),
        });
        events.push((t, i, None));
        if rng.chance(0.05) {
            let c = &out[i];
            let renamed = if rng.chance(0.5) {
                // A change of legal form keeps the trade name.
                let base = c.name.split_whitespace().take(2).collect::<Vec<_>>().join(" ");
                format!("{base} {}", legal(&mut rng))
            } else {
                format!("{} {}", c.name.split_whitespace().next().unwrap_or("Neu"), rng.pick(c.branches[0].stems))
            };
            if renamed != c.name {
                events.push((t + rng.exp(n as f64 / 4.0), i, Some(renamed)));
            }
        }
    }
    (out, events, root)
}

fn base_row(c: &Company) -> Value {
    json!({
        "id": format!("${}", c.key), "slug": c.slug, "name": c.name, "district": c.place.district,
        "branchCodes": c.branches.iter().map(|b| b.code).collect::<Vec<_>>(), "listedOn": c.listed_on,
    })
}

fn search_row(c: &Company) -> Value {
    let mut row = base_row(c);
    row["city"] = json!(c.place.town);
    row["branchTitles"] = json!(c.branches.iter().map(|b| b.title).collect::<Vec<_>>());
    row["description"] = json!(c.description);
    row["lat"] = json!(c.lat);
    row["lng"] = json!(c.lng);
    row
}

fn timeline(companies: &mut [Company], events: Vec<(f64, usize, Option<String>)>, search: bool, rng: &mut Rng) -> Vec<Cmd> {
    let mut tl = Timeline::default();
    for (t, i, rename) in events {
        let c = &mut companies[i];
        match rename {
            None => {
                let mut body = base_row(c);
                body.as_object_mut().unwrap().remove("id");
                if search {
                    let row = search_row(c);
                    for f in ["city", "branchTitles", "description", "lat", "lng"] {
                        body[f] = row[f].clone();
                    }
                }
                tl.push(t, &c.key, "list-company", "listing/list-company", body, 200).capture = Some(c.key.clone());
            }
            Some(name) => {
                c.name = name.clone();
                tl.push(t, &c.key, "rename-company", "listing/rename-company", json!({ "id": format!("${}", c.key), "name": name }), 200);
                if rng.chance(0.04) {
                    tl.push(t + 0.5, "unknown", "rename-company", "listing/rename-company", json!({ "id": UNKNOWN_ID, "name": name }), 409);
                }
            }
        }
    }
    tl.finish()
}

fn districts(companies: &[Company]) -> Vec<&'static str> {
    let mut d: Vec<&str> = companies.iter().map(|c| c.place.district).collect();
    d.sort();
    d.dedup();
    d
}

pub fn generate_directory(scale: f64, seed: u64) -> Draft {
    let (mut companies, events, root) = population(scale, seed);
    let mut rng = root.fork("directory-renames");
    let commands = timeline(&mut companies, events, false, &mut rng);
    let n = companies.len() as u64;

    let mut checks = vec![
        Check::Query {
            name: "find-total".into(),
            query: "listing/find-companies?pageSize=1".into(),
            page_size: None,
            total: Some(n),
            total_min: None,
            total_max: None,
            rows: vec![],
            optional_ids: vec![],
            exact: false,
            converge: true,
            key: id_key(),
        },
        Check::Query {
            name: "map-all".into(),
            query: "listing/map-companies".into(),
            page_size: Some(5000),
            total: Some(n),
            total_min: None,
            total_max: None,
            rows: companies.iter().map(base_row).collect(),
            optional_ids: vec![],
            exact: true,
            converge: false,
            key: id_key(),
        },
    ];
    let mut srng = root.fork("samples");
    for _ in 0..10.min(companies.len()) {
        let c = srng.pick(&companies);
        checks.push(lookup(&format!("by-slug-{}", c.key), &format!("listing/get-company-by-slug?slug={}", enc(&c.slug)), vec![base_row(c)]));
    }
    checks.push(lookup("by-slug-missing", "listing/get-company-by-slug?slug=gibt-es-nicht", vec![]));

    let ds = districts(&companies);
    let mut q = root.fork("queries");
    let pages = n.div_ceil(15).max(1);
    let mut queries = Vec::new();
    for _ in 0..read_count(scale) {
        let x = q.f64();
        let d = *q.pick(&ds);
        let b = q.pick_weighted(BRANCHES, |b| b.weight).code;
        queries.push(if x < 0.20 {
            Query { kind: "page-by-name".into(), path: format!("listing/find-companies?sort=name&page={}", 1 + q.below(pages.min(10))), expect: 200 }
        } else if x < 0.25 {
            Query { kind: "deep-page".into(), path: format!("listing/find-companies?page={}&pageSize=50", 1 + q.below(n.div_ceil(50).max(1))), expect: 200 }
        } else if x < 0.33 {
            Query { kind: "newest-first".into(), path: "listing/find-companies?sort=-listedOn".into(), expect: 200 }
        } else if x < 0.48 {
            Query { kind: "filter-district".into(), path: format!("listing/find-companies?districts={d}"), expect: 200 }
        } else if x < 0.53 {
            let d2 = *q.pick(&ds);
            Query { kind: "filter-two-districts".into(), path: format!("listing/find-companies?districts={d}&districts={d2}&sort=-listedOn"), expect: 200 }
        } else if x < 0.63 {
            Query { kind: "filter-branch".into(), path: format!("listing/find-companies?branch={b}"), expect: 200 }
        } else if x < 0.68 {
            let b2 = q.pick(BRANCHES).code;
            Query { kind: "filter-any-branch".into(), path: format!("listing/find-companies?branches={b}&branches={b2}"), expect: 200 }
        } else if x < 0.75 {
            Query { kind: "filter-district-branch".into(), path: format!("listing/find-companies?districts={d}&branch={b}&sort=name"), expect: 200 }
        } else if x < 0.88 {
            let c = q.pick(&companies);
            Query { kind: "slug-hit".into(), path: format!("listing/get-company-by-slug?slug={}", enc(&c.slug)), expect: 200 }
        } else if x < 0.92 {
            Query { kind: "slug-miss".into(), path: format!("listing/get-company-by-slug?slug={}-gmbh", enc(&slugify(q.pick(LAST_NAMES)))), expect: 200 }
        } else if x < 0.98 {
            Query { kind: "map-district".into(), path: format!("listing/map-companies?districts={d}"), expect: 200 }
        } else {
            Query { kind: "bad-parameter".into(), path: format!("listing/find-companies?district={d}"), expect: 400 }
        });
    }

    Draft {
        description: format!("{n} companies with German names, legal forms, umlauts, WZ 2008 branches and {} districts, listed over 2019-2026; 5% renamed later.", ds.len()),
        entities: BTreeMap::from([("companies".into(), n)]),
        commands,
        queries,
        checks,
        observers: Default::default(),
    }
}

/// A word a visitor would type, with the mistakes visitors make.
fn search_term(q: &mut Rng, c: &Company) -> (String, &'static str) {
    let words: Vec<String> = c
        .name
        .split_whitespace()
        .chain(c.branches[0].title.split_whitespace())
        .filter(|w| w.chars().count() >= 5 && w.chars().all(|ch| ch.is_alphabetic() || ch == '-'))
        .map(|w| w.trim_matches('-').to_string())
        .collect();
    let word = if words.is_empty() { c.place.town.to_string() } else { q.pick(&words).clone() };
    let lower = word.to_lowercase();
    match q.below(8) {
        0 | 1 => (lower, "word"),
        2 if lower.chars().any(|ch| "äöüß".contains(ch)) => (transliterate(&lower), "word-folded"),
        3 if lower.chars().any(|ch| "äöü".contains(ch)) => (lower.replace('ä', "a").replace('ö', "o").replace('ü', "u"), "word-second-spelling"),
        4 => (lower.chars().take(4.max(lower.chars().count() / 2)).collect(), "prefix"),
        5 if lower.chars().count() >= 6 => {
            let mut chars: Vec<char> = lower.chars().collect();
            let i = 1 + q.below((chars.len() - 3) as u64) as usize;
            chars.swap(i, i + 1);
            (chars.into_iter().collect(), "typo-swap")
        }
        6 if lower.chars().count() >= 6 => {
            let mut chars: Vec<char> = lower.chars().collect();
            chars.remove(1 + q.below((chars.len() - 2) as u64) as usize);
            (chars.into_iter().collect(), "typo-missing-letter")
        }
        _ => (format!("{} {}", lower, c.place.town.to_lowercase()), "two-words"),
    }
}

pub fn generate_search(scale: f64, seed: u64) -> Draft {
    let (mut companies, events, root) = population(scale, seed);
    let mut rng = root.fork("search-renames");
    let commands = timeline(&mut companies, events, true, &mut rng);
    let n = companies.len() as u64;

    let mut checks = vec![
        Check::Query {
            name: "find-total".into(),
            query: "listing/find-companies?pageSize=1".into(),
            page_size: None,
            total: Some(n),
            total_min: None,
            total_max: None,
            rows: vec![],
            optional_ids: vec![],
            exact: false,
            converge: true,
            key: id_key(),
        },
        Check::Query {
            name: "tuned-total".into(),
            query: "listing/find-companies-tuned?pageSize=1".into(),
            page_size: None,
            total: Some(n),
            total_min: None,
            total_max: None,
            rows: vec![],
            optional_ids: vec![],
            exact: false,
            converge: true,
            key: id_key(),
        },
        Check::Query {
            name: "all-by-name".into(),
            query: "listing/find-companies?sort=name".into(),
            page_size: Some(50),
            total: Some(n),
            total_min: None,
            total_max: None,
            rows: companies.iter().map(search_row).collect(),
            optional_ids: vec![],
            exact: true,
            converge: false,
            key: id_key(),
        },
    ];
    // A company's own slug words find it: each sample asks for its full name and expects it among the hits.
    let mut srng = root.fork("samples");
    for _ in 0..6.min(companies.len()) {
        let c = srng.pick(&companies);
        checks.push(Check::Query {
            name: format!("finds-{}", c.key),
            query: format!("listing/find-companies?q={}&pageSize=50&districts={}", enc(&c.name), c.place.district),
            page_size: None,
            total: None,
            total_min: Some(1),
            total_max: None,
            rows: vec![json!({ "id": format!("${}", c.key), "name": c.name })],
            optional_ids: vec![],
            exact: false,
            converge: false,
            key: id_key(),
        });
    }

    let ds = districts(&companies);
    let mut q = root.fork("queries");
    let mut queries = Vec::new();
    for _ in 0..read_count(scale) {
        let x = q.f64();
        let c = q.pick(&companies);
        let (term, kind) = search_term(&mut q, c);
        let place = q.pick_weighted(PLACES, |p| p.weight);
        queries.push(if x < 0.45 {
            Query { kind: kind.into(), path: format!("listing/find-companies?q={}", enc(&term)), expect: 200 }
        } else if x < 0.55 {
            Query { kind: "word-and-district".into(), path: format!("listing/find-companies?q={}&districts={}", enc(&term), c.place.district), expect: 200 }
        } else if x < 0.62 {
            Query { kind: "word-and-branch".into(), path: format!("listing/find-companies?q={}&branch={}", enc(&term), c.branches[0].code), expect: 200 }
        } else if x < 0.70 {
            Query { kind: "nearest".into(), path: format!("listing/find-companies?sort=distance&near={},{}", place.lat, place.lng), expect: 200 }
        } else if x < 0.76 {
            Query { kind: "word-then-nearest".into(), path: format!("listing/find-companies?q={}&sort=distance&near={},{}", enc(&term), place.lat, place.lng), expect: 200 }
        } else if x < 0.84 {
            Query { kind: "browse-by-name".into(), path: format!("listing/find-companies?sort=name&page={}&districts={}", 1 + q.below(5), q.pick(&ds)), expect: 200 }
        } else if x < 0.92 {
            Query { kind: "tuned-word".into(), path: format!("listing/find-companies-tuned?q={}", enc(&term)), expect: 200 }
        } else if x < 0.97 {
            Query { kind: "no-hit".into(), path: format!("listing/find-companies?q={}", enc(q.pick(&["xylophonbau", "raumfahrtagentur", "kaviarimport", "surfschule"]))), expect: 200 }
        } else {
            Query { kind: "bad-parameter".into(), path: "listing/find-companies?sort=distance".into(), expect: 400 }
        });
    }

    Draft {
        description: format!("The directory's {n} companies with city, branch titles, descriptions and coordinates; reads are word searches with folding, second spellings, prefixes, typos, facets and distance."),
        entities: BTreeMap::from([("companies".into(), n)]),
        commands,
        queries,
        checks,
        observers: Default::default(),
    }
}
