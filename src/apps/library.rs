//! library: a city library with three branches. Librarians catalog titles (a policy stocks the
//! first copy) and add copies; readers sign up (one card per e-mail), borrow, renew at most twice,
//! reserve copies others have on loan and return them. Some loans run late: the process manager
//! sends the reminder mail, marks the loan overdue and charges a fee, a policy blocks the reader,
//! and the payment provider's webhook settles the fee and unblocks them.
//!
//! Every step that depends on an asynchronous reaction waits for the read side to show it
//! (`resolve`), so the end state is the same on every target however fast it projects.

use super::{mailbox, person};
use crate::prng::Rng;
use crate::workload::*;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};

struct BranchSite {
    name: &'static str,
    code: &'static str,
    lat: f64,
    lng: f64,
}

const SITES: &[BranchSite] = &[
    BranchSite { name: "Zentralbibliothek", code: "ZB", lat: 51.9618, lng: -12.3704 },
    BranchSite { name: "Kinderhaus", code: "KH", lat: 51.9932, lng: -12.3961 },
    BranchSite { name: "Hiltrup", code: "HI", lat: 51.9036, lng: -12.3582 },
];

const GENRES: &[(&str, f64, &[&str])] = &[
    ("Roman", 30.0, &["Familie", "Liebe", "Nachkriegszeit", "Heimat", "Gesellschaft", "Erinnerung"]),
    ("Thriller", 12.0, &["Verschwörung", "Tiefsee", "Spionage", "Entführung"]),
    ("Kriminalroman", 14.0, &["Münsterland", "Eifel", "Ermittlung", "Mord", "Kommissarin"]),
    ("Jugendbuch", 10.0, &["Freundschaft", "Roadtrip", "Erwachsenwerden", "Schule"]),
    ("Kinderbuch", 10.0, &["Tiere", "Abenteuer", "Bauernhof", "Piraten"]),
    ("Sachbuch", 14.0, &["Psychologie", "Klimawandel", "Geschichte", "Ernährung", "Wissenschaftsgeschichte"]),
    ("Fantasy", 5.0, &["Drachen", "Magie", "Zauberschule"]),
    ("Reiseführer", 3.0, &["Ostsee", "Toskana", "Norwegen", "Alpen"]),
    ("Kochbuch", 2.0, &["Vegetarisch", "Backen", "Westfälische Küche"]),
];

const TITLE_A: &[&str] = &["Die Vermessung", "Das Schweigen", "Der Sommer", "Die Stille", "Das Erbe", "Der Schatten", "Die Rückkehr", "Das Geheimnis", "Der Fluss", "Die Insel", "Das Haus", "Der letzte Zug", "Die Tochter", "Das Lied", "Der Garten"];
const TITLE_B: &[&str] = &["der Welt", "am See", "von Münster", "im Moor", "der Füchse", "über dem Watt", "unter Eichen", "des Uhrmachers", "an der Ems", "der Großmutter", "im Nebel", "hinter dem Deich", "zwischen den Jahren", "der Möwen", "aus Glas"];

struct Title {
    key: String,
    title: String,
    authors: String,
    isbn: String,
    genre: &'static str,
    year: i64,
    subjects: Vec<&'static str>,
}

struct Copy {
    key: String,
    title_ix: usize,
    site: usize,
    shelf: String,
    subjects: Vec<&'static str>,
    status: &'static str,
    withdrawn: bool,
    /// A copy with an open loan remains in the catalog, but can never be checked out again.
    taken: bool,
    /// The read-side status the next check-out waits for (None: the copy is fresh).
    wait_for: Option<&'static str>,
    last_reader: Option<usize>,
    /// The mark of the last loan's return, which brings the copy back.
    back: Option<String>,
    /// When the copy is free again in simulated time.
    free_at: f64,
}

struct Reader {
    key: String,
    email_key: String,
    name: String,
    email: String,
    card: String,
    ready_at: f64,
    status: &'static str,
    closed: bool,
    had_fee: bool,
}

fn isbn(rng: &mut Rng) -> String {
    let digits: Vec<u32> = [9, 7, 8, 3].into_iter().chain((0..8).map(|_| rng.below(10) as u32)).collect();
    let sum: u32 = digits.iter().enumerate().map(|(i, d)| if i % 2 == 0 { *d } else { d * 3 }).sum();
    let check = (10 - sum % 10) % 10;
    let d: String = digits.iter().map(|d| char::from(b'0' + *d as u8)).collect();
    format!("{}-{}-{}-{}-{}", &d[0..3], &d[3..4], &d[4..7], &d[7..12], check)
}

fn catalog_row(c: &Copy, titles: &[Title]) -> Value {
    let t = &titles[c.title_ix];
    let s = &SITES[c.site];
    json!({ "id": format!("${}", c.key), "titleId": format!("${}", t.key), "title": t.title, "authors": t.authors, "subjects": c.subjects, "genre": t.genre, "branch": s.name, "lat": s.lat, "lng": s.lng, "shelfMark": c.shelf, "status": c.status })
}

/// Before a copy's next step after a loan: the loan shows as returned, then the catalog shows
/// the copy back. Waiting on the catalog alone would pass on its stale row from before the loan.
fn await_back(tl: &mut Timeline, at: f64, copy: &Copy, status: &str, readers: &[Reader], title: &str) {
    let back = copy.back.clone().expect("a copy back from a loan has a return");
    let copy_id = format!("${}", copy.key);
    let prev = format!("${}", readers[copy.last_reader.expect("a copy back from a loan has a last reader")].key);
    let wait = tl.push(at - 0.01, &copy.key, "await-returned", "", Value::Null, 0);
    wait.after = vec![back.clone()];
    wait.resolve = Some(Resolve::new(&format!("circulation/list-loans?copyId={copy_id}&statuses=returned"), 100, "readerId", &prev, None));
    let wait = tl.push(at - 0.005, &copy.key, "await-shelved", "", Value::Null, 0);
    wait.after = vec![back];
    wait.resolve = Some(Resolve::new(&format!("circulation/search-catalog?q={}&status={status}", enc(title)), 50, "id", &copy_id, None));
}

pub fn generate(scale: f64, seed: u64) -> Draft {
    let root = Rng::new(seed).fork("library");
    let mut rng = root.fork("stock");
    let n_titles = scaled(3000, scale);
    let n_extra = scaled(1500, scale);
    let n_readers = scaled(4000, scale).max(4);
    let n_loans = scaled(6000, scale);
    let mut tl = Timeline::default();

    // ---- readers --------------------------------------------------------------------------------
    let mut readers: Vec<Reader> = Vec::new();
    let mut emails = HashSet::new();
    let mut t = 0.0;
    for i in 1..=n_readers {
        t += rng.exp(0.5);
        let (name, first, last) = person(&mut rng);
        let mut email = mailbox(&first, &last, &mut rng);
        while !emails.insert(email.clone()) {
            let (l, d) = email.split_once('@').unwrap();
            email = format!("{l}{}@{d}", rng.range(1, 99));
        }
        let key = format!("reader-{i}");
        let email_key = format!("email:{email}");
        tl.push(t, &email_key, "register-reader", "members/register-reader", json!({ "name": name, "email": email }), 200).capture = Some(key.clone());
        if rng.chance(0.02) {
            tl.push(t + 0.2, &email_key, "register-reader", "members/register-reader", json!({ "name": format!("{first} {}", last.to_uppercase()), "email": email }), 409);
        }
        let card = format!("MS-{}", 100000 + i);
        let mut r = Reader { key: key.clone(), email_key: email_key.clone(), name, email, card: String::new(), ready_at: f64::INFINITY, status: "registered", closed: false, had_fee: false };
        if rng.chance(0.95) {
            tl.push(t + 0.5, &email_key, "issue-card", "members/issue-card", json!({ "id": format!("${key}"), "cardNumber": card, "validUntil": format!("{}-{:02}-28", rng.range(2027, 2028), rng.range(1, 12)) }), 200).mark = Some(format!("{key}-card"));
            r.card = card;
            r.ready_at = t + 0.5;
            r.status = "active";
        }
        readers.push(r);
    }

    // ---- titles and copies ----------------------------------------------------------------------
    let mut titles = Vec::new();
    let mut copies: Vec<Copy> = Vec::new();
    let mut t = 0.0;
    let mut title_at = Vec::new();
    for i in 1..=n_titles {
        t += rng.exp(1.0);
        let (genre, _, subjects_pool) = rng.pick_weighted(GENRES, |g| g.1);
        let mut subjects: Vec<&'static str> = Vec::new();
        for _ in 0..rng.range(1, 3) {
            let s = *rng.pick(subjects_pool);
            if !subjects.contains(&s) {
                subjects.push(s);
            }
        }
        let author = person(&mut rng);
        let authors = if rng.chance(0.1) { format!("{} und {}", author.0, person(&mut rng).0) } else { author.0.clone() };
        let title = Title {
            key: format!("title-{i}"),
            title: format!("{} {}", rng.pick(TITLE_A), rng.pick(TITLE_B)),
            authors,
            isbn: isbn(&mut rng),
            genre,
            year: rng.range(1965, 2026),
            subjects,
        };
        let site = rng.below(SITES.len() as u64) as usize;
        let s = &SITES[site];
        let shelf = format!("{} {}", &genre[..2], crate::data::transliterate(&author.2).chars().take(4).collect::<String>());
        let copy_key = format!("copy-{}", copies.len() + 1);
        tl.push(t, &title.key, "catalog-title", "cataloging/catalog-title", json!({
            "title": title.title, "authors": title.authors, "isbn": title.isbn, "genre": title.genre, "year": title.year,
            "subjects": title.subjects, "branch": s.name, "lat": s.lat, "lng": s.lng,
            "inventoryNumber": format!("{}-{}-{:05}", s.code, title.year, i), "shelfMark": shelf,
        }), 200)
        .capture = Some(title.key.clone());
        // Learn the policy copy's id while it is the title's only copy: every add-copy of the
        // title runs on the title's key after this, so no extra copy exists yet.
        tl.push(t + 0.001, &title.key, "await-first-copy", "", Value::Null, 0).resolve =
            Some(Resolve::new(&format!("circulation/search-catalog?q={}&branches={}", enc(&title.title), enc(s.name)), 50, "titleId", &format!("${}", title.key), Some(&copy_key)));
        copies.push(Copy { key: copy_key, title_ix: titles.len(), site, shelf, subjects: title.subjects.clone(), status: "available", withdrawn: false, taken: false, wait_for: Some("first"), last_reader: None, back: None, free_at: t + 3.0 });
        titles.push(title);
        title_at.push(t);
    }
    for j in 0..n_extra {
        let at = rng.f64() * t + 5.0;
        let ix = rng.below(titles.len() as u64) as usize;
        let tt = &titles[ix];
        let site = rng.below(SITES.len() as u64) as usize;
        let s = &SITES[site];
        let key = format!("copy-{}", copies.len() + 1);
        let shelf = copies.iter().find(|c| c.title_ix == ix).map(|c| c.shelf.clone()).unwrap_or_default();
        let at = at.max(ix as f64 + 2.0).max(title_at[ix] + 0.01);
        tl.push(at, &tt.key, "add-copy", "circulation/add-copy", json!({
            "titleId": format!("${}", tt.key), "title": tt.title, "authors": tt.authors, "subjects": tt.subjects, "genre": tt.genre,
            "branch": s.name, "lat": s.lat, "lng": s.lng, "inventoryNumber": format!("{}-{}-{:05}X{j}", s.code, tt.year, ix + 1), "shelfMark": shelf,
        }), 200)
        .capture = Some(key.clone());
        copies.push(Copy { key, title_ix: ix, site, shelf, subjects: tt.subjects.clone(), status: "available", withdrawn: false, taken: false, wait_for: None, last_reader: None, back: None, free_at: at + 1.0 });
    }

    // ---- loans ----------------------------------------------------------------------------------
    let mut loans_rows = Vec::new();
    let mut fines_rows = Vec::new();
    let mut reminders = 0u64;
    let mut fee_ix = 0;
    let span = t + 10.0;
    let mut pairs = HashSet::new();
    for k in 1..=n_loans {
        let ci = rng.below(copies.len() as u64) as usize;
        if copies[ci].withdrawn || copies[ci].taken {
            continue;
        }
        let start = rng.below(readers.len() as u64) as usize;
        let mut ri = start;
        let mut found = false;
        for _ in 0..readers.len() {
            if readers[ri].status == "active" && !readers[ri].had_fee && !readers[ri].card.is_empty() && !pairs.contains(&(ci, ri)) {
                found = true;
                break;
            }
            ri = (ri + 1) % readers.len();
        }
        if !found {
            continue;
        }
        pairs.insert((ci, ri));
        let at = copies[ci].free_at.max(rng.f64() * span).max(readers[ri].ready_at) + 1.0;
        let copy_id = format!("${}", copies[ci].key);
        let reader_id = format!("${}", readers[ri].key);
        let title_text = titles[copies[ci].title_ix].title.clone();
        let site_name = SITES[copies[ci].site].name;
        let loan_key = format!("loan-{k}");
        let loan_id = format!("${loan_key}");
        let x = rng.f64();
        let late = x < 0.06 && !readers[ri].had_fee && readers[ri].status == "active";
        let reminded_only = !late && x < 0.14;
        let (due, remind) = if late {
            (format!("2026-0{}-{:02}T17:00:00Z", 1 + k % 9, 1 + k % 28), format!("2026-0{}-{:02}T08:00:00Z", 1 + k % 9, 1 + k % 28))
        } else if reminded_only {
            (format!("2099-{:02}-{:02}T17:00:00Z", 1 + k % 12, 1 + k % 28), format!("2026-0{}-{:02}T08:00:00Z", 1 + k % 9, 1 + k % 28))
        } else {
            (format!("2099-{:02}-{:02}T17:00:00Z", 1 + k % 12, 1 + k % 28), format!("2099-{:02}-{:02}T08:00:00Z", 1 + k % 12, 1 + k % 25))
        };
        let mut due_at = due.clone();
        // Check-out: a fresh policy copy waits until the catalog shows it, a returned copy until it is shelved.
        let c = tl.push(at, &copies[ci].key, "check-out-copy", "circulation/check-out-copy", json!({ "id": copy_id, "readerId": reader_id, "email": readers[ri].email, "dueAt": due, "remindAt": remind }), 200);
        // Without the card the reader is not active yet, and a fee could not block them.
        c.after = vec![format!("{}-card", readers[ri].key)];
        c.mark = Some(format!("{loan_key}-out"));
        let timer_id = format!("{copy_id}|{reader_id}");
        let loan_query = format!("circulation/list-loans?copyId={copy_id}");
        if late || reminded_only {
            // The remind date is past, so the timer is due once the loan exists, not at the answer.
            let due = Resolve::new(&loan_query, 100, "readerId", &reader_id, None);
            c.track = Some(Track::Timer { id: timer_id.clone(), after_ms: 0, due: Some(due) });
        }
        match copies[ci].wait_for {
            Some("first") => {
                // Only await-first-copy captures the policy copy; here the catalog shows that very copy.
                c.resolve = Some(Resolve::new(&format!("circulation/search-catalog?q={}&branches={}", enc(&title_text), enc(site_name)), 50, "id", &copy_id, None));
            }
            Some(status) => {
                c.after.extend(copies[ci].back.clone());
                await_back(&mut tl, at, &copies[ci], status, &readers, &title_text);
            }
            None => {}
        }
        // The catalog must show the loan before anyone waits for the copy to come back, or a
        // lagging catalog still showing the old "available" would pass that wait. On the loan's
        // key, so the return cannot overtake it; after the loan shows, so the previous loan's
        // stale "on-loan" row cannot pass it either.
        // The policy mints the loan id; capture it before renewals, returns, and fee payment.
        let listed = tl.push(at + 0.0005, &loan_key, "await-loan-listed", "", Value::Null, 0);
        listed.after = vec![format!("{loan_key}-out")];
        listed.resolve = Some(Resolve::new(&loan_query, 100, "readerId", &reader_id, Some(&loan_key)));
        let on_loan = tl.push(at + 0.001, &loan_key, "await-on-loan", "", Value::Null, 0);
        on_loan.after = vec![loan_key.clone()];
        on_loan.resolve = Some(Resolve::new(&format!("circulation/search-catalog?q={}&status=on-loan", enc(&title_text)), 50, "id", &copy_id, None));
        if rng.chance(0.03) {
            let other = (ri + 7) % readers.len();
            tl.push(at + 0.2, &copies[ci].key, "check-out-copy", "circulation/check-out-copy", json!({ "id": copy_id, "readerId": format!("${}", readers[other].key), "email": readers[other].email, "dueAt": due, "remindAt": remind }), 409);
        }
        let mut lt = at + rng.exp(20.0);
        let mut status: &'static str;
        let mut held_for: Option<usize> = None;
        let mut returned = None;
        if late {
            // The timers fire at once: reminder, overdue, fee, block. Wait for each before the next step.
            // No witness here: the return must wait for the actual overdue row, or it can overtake
            // the deadline timer and mark-loan-overdue is then rejected while "returned" (no fee).
            let c = tl.push(lt, &loan_key, "return-loan", "circulation/return-loan", json!({ "id": loan_id, "returnedOn": "2026-10-12" }), 200);
            c.mark = Some(format!("{loan_key}-back"));
            c.resolve =
                Some(Resolve::new(&format!("{loan_query}&statuses=overdue"), 100, "readerId", &reader_id, None));
            // Return first, then pay: the fee stays and the reader stays blocked until the webhook.
            fee_ix += 1;
            let fee_key = format!("fee-{fee_ix}");
            let body = json!({ "reference": format!("${fee_key}"), "paidOn": "2026-10-14", "amount": 200 });
            let pay_at = lt + rng.exp(10.0);
            let c = tl.push(pay_at, &fee_key, "webhook-fee-paid", "hooks/payments/fee-paid", body.clone(), 200);
            c.sign = Some(Sign { header: "X-Signature".into(), valid: true });
            c.resolve = Some(Resolve::new(&format!("fines/list-fines?readerId={reader_id}&status=outstanding"), 50, "loanId", &loan_id, Some(&fee_key)).witness(&timer_id));
            // The block policy must have run, or the unblock would find the reader still active.
            let wait = tl.push(pay_at - 0.01, &fee_key, "await-blocked", "", Value::Null, 0);
            wait.after = vec![format!("{loan_key}-back")];
            wait.resolve = Some(Resolve::new("members/list-readers?status=blocked", 100, "id", &reader_id, None));
            if rng.chance(0.2) {
                tl.push(pay_at + 0.5, &fee_key, "webhook-fee-paid", "hooks/payments/fee-paid", body.clone(), 200).sign = Some(Sign { header: "X-Signature".into(), valid: true });
            }
            if rng.chance(0.1) {
                tl.push(pay_at + 0.3, &fee_key, "webhook-bad-signature", "hooks/payments/fee-paid", body, 401).sign = Some(Sign { header: "X-Signature".into(), valid: false });
            }
            readers[ri].had_fee = true;
            reminders += 1;
            status = "returned";
            returned = Some("2026-10-12");
            fines_rows.push(json!({ "id": format!("${fee_key}"), "readerId": reader_id, "loanId": loan_id, "amount": 200, "paidOn": "2026-10-14", "status": "paid" }));
            copies[ci].wait_for = Some("available");
            copies[ci].status = "available";
        } else {
            let mut first = Some(Resolve::new(&loan_query, 100, "readerId", &reader_id, None));
            if reminded_only {
                first = Some(Resolve::new(&format!("{loan_query}&statuses=reminded"), 100, "readerId", &reader_id, None).witness(&timer_id));
                reminders += 1;
            }
            status = if reminded_only { "reminded" } else { "on-loan" };
            if !reminded_only {
                let renewals = if rng.chance(0.3) { rng.range(1, 3) } else { 0 };
                for r in 1..=renewals {
                    let next_due = format!("2099-{:02}-{:02}T17:00:00Z", 1 + (k + r as u64) % 12, 1 + k % 28);
                    let c = tl.push(lt, &loan_key, "renew-loan", "circulation/renew-loan", json!({ "id": loan_id, "dueAt": next_due, "remindAt": format!("2099-{:02}-{:02}T08:00:00Z", 1 + (k + r as u64) % 12, 1 + k % 25) }), if r <= 2 { 200 } else { 409 });
                    c.resolve = first.take();
                    if r <= 2 { due_at = next_due; }
                    lt += rng.exp(5.0);
                }
                if rng.chance(0.12) {
                    let holder = (ri + 1 + rng.below(readers.len() as u64 - 1) as usize) % readers.len();
                    if !readers[holder].closed {
                        let c = tl.push(lt, &loan_key, "place-hold", "circulation/place-hold", json!({ "id": loan_id, "heldFor": format!("${}", readers[holder].key) }), 200);
                        c.resolve = first.take();
                        held_for = Some(holder);
                        lt += rng.exp(5.0);
                        if rng.chance(0.3) {
                            tl.push(lt, &loan_key, "renew-loan", "circulation/renew-loan", json!({ "id": loan_id, "dueAt": "2099-12-30T17:00:00Z", "remindAt": "2099-12-27T08:00:00Z" }), 409);
                            lt += 1.0;
                        }
                    }
                }
            }
            if rng.chance(0.8) {
                lt += rng.exp(30.0);
                let c = tl.push(lt, &loan_key, "return-loan", "circulation/return-loan", json!({ "id": loan_id, "returnedOn": "2026-11-02" }), 200);
                c.mark = Some(format!("{loan_key}-back"));
                c.resolve = first.take();
                status = "returned";
                returned = Some("2026-11-02");
                if held_for.is_some() {
                    copies[ci].wait_for = Some("on-hold");
                    copies[ci].status = "on-hold";
                } else {
                    copies[ci].wait_for = Some("available");
                    copies[ci].status = "available";
                }
            } else {
                copies[ci].status = "on-loan";
                copies[ci].wait_for = Some("on-loan");
                if let Some(r) = first.take() {
                    // Nobody touches this loan again: wait for it anyway, so its id is known for the checks.
                    let wait = tl.push(lt, &loan_key, "await-loan", "", Value::Null, 0);
                    wait.after = vec![loan_key.clone()];
                    wait.resolve = Some(r);
                }
            }
        }
        let mut row = json!({ "id": loan_id, "copyId": copy_id, "readerId": reader_id, "title": title_text, "dueAt": super::stored_instant(&due_at), "heldFor": "", "returnedOn": "", "status": status });
        if let Some(r) = returned {
            row["returnedOn"] = json!(r);
        }
        if let Some(h) = held_for {
            row["heldFor"] = json!(format!("${}", readers[h].key));
        }
        loans_rows.push(row);
        copies[ci].last_reader = Some(ri);
        copies[ci].back = Some(format!("{loan_key}-back"));
        copies[ci].free_at = if copies[ci].status == "on-loan" { f64::INFINITY } else { lt + 2.0 };
        if copies[ci].status == "on-loan" {
            copies[ci].taken = true; // still cataloged, but unavailable for later loans
        }
    }

    // ---- withdrawals and closed accounts --------------------------------------------------------
    for c in copies.iter_mut() {
        if c.status == "available" && rng.chance(0.03) {
            let at = c.free_at.min(span * 3.0) + 1.0;
            if c.wait_for == Some("first") {
                continue; // a never-used policy copy: its id is not known to the client
            }
            if let Some(s) = c.wait_for {
                await_back(&mut tl, at, c, s, &readers, &titles[c.title_ix].title);
            }
            tl.push(at, &c.key, "withdraw-copy", "circulation/withdraw-copy", json!({ "id": format!("${}", c.key), "reason": "damaged" }), 200).after = c.back.iter().cloned().collect();
            c.withdrawn = true;
        } else if c.status == "on-loan" && rng.chance(0.01) {
            tl.push(span * 3.0, &c.key, "withdraw-copy", "circulation/withdraw-copy", json!({ "id": format!("${}", c.key), "reason": "lost" }), 409);
        }
    }
    let lending: HashSet<String> = loans_rows.iter().map(|r| r["readerId"].as_str().unwrap().to_string()).collect();
    let holders: HashSet<String> = loans_rows.iter().filter_map(|r| r["heldFor"].as_str().map(String::from)).collect();
    for r in readers.iter_mut() {
        let id = format!("${}", r.key);
        if !lending.contains(&id) && !holders.contains(&id) && rng.chance(0.03) {
            tl.push(span * 3.0, &r.email_key, "close-account", "members/close-account", json!({ "id": id }), 200);
            r.closed = true;
        }
    }

    // ---- expected end state ---------------------------------------------------------------------
    let fee_readers: HashSet<String> = fines_rows.iter().map(|f| f["readerId"].as_str().unwrap().to_string()).collect();
    let live_copies: Vec<&Copy> = copies.iter().filter(|c| !c.withdrawn && c.wait_for != Some("first")).collect();
    let unknown_copies: Vec<String> = copies.iter().filter(|c| c.wait_for == Some("first")).map(|c| format!("${}", c.key)).collect();
    let readers_live: Vec<&Reader> = readers.iter().filter(|r| !r.closed).collect();
    let q = |name: &str, query: &str, ps: u32, total: Option<u64>, rows: Vec<Value>, exact: bool, key: Vec<String>| Check::Query {
        name: name.into(),
        query: query.into(),
        page_size: Some(ps),
        total,
        total_min: None,
        total_max: None,
        rows,
        optional_ids: vec![],
        exact,
        converge: total.is_some(),
        key,
    };
    let checks = vec![
        q("titles", "cataloging/list-titles", 50, Some(titles.len() as u64),
            titles.iter().map(|t| json!({ "id": format!("${}", t.key), "title": t.title, "authors": t.authors, "isbn": t.isbn, "genre": t.genre, "year": t.year, "subjects": t.subjects })).collect(), true, id_key()),
        // Policy copies nobody borrowed keep an id the client never learns: they count, but are not compared by row.
        q("catalog", "circulation/search-catalog?sort=title,branch", 50, Some((live_copies.len() + unknown_copies.len()) as u64), live_copies.iter().map(|c| catalog_row(c, &titles)).collect(), false, id_key()),
        q("loans", "circulation/list-loans", 100, Some(loans_rows.len() as u64), loans_rows, true, vec!["copyId".into(), "readerId".into()]),
        q("readers", "members/list-readers", 100, Some(readers_live.len() as u64),
            readers_live.iter().map(|r| {
                let status = if fee_readers.contains(&format!("${}", r.key)) { "active" } else { r.status };
                let mut row = json!({ "id": format!("${}", r.key), "name": r.name, "email": r.email, "status": status });
                if !r.card.is_empty() { row["cardNumber"] = json!(r.card); }
                row
            }).collect(), true, id_key()),
        q("fines", "fines/list-fines", 200, Some(fines_rows.len() as u64), fines_rows, true, id_key()),
        Check::Mock { name: "reminder-mails".into(), system: "mailer".into(), tokens: vec![], min_calls: reminders, converge: true },
    ];

    let mut qr = root.fork("queries");
    let mut queries = Vec::new();
    for _ in 0..read_count(scale) {
        let x = qr.f64();
        let tt = qr.pick(&titles);
        let word = tt.title.split_whitespace().last().unwrap_or("Welt").to_lowercase();
        let site = qr.pick(SITES);
        queries.push(if x < 0.25 {
            Query { kind: "catalog-word".into(), path: format!("circulation/search-catalog?q={}", enc(&word)), expect: 200 }
        } else if x < 0.35 {
            Query { kind: "catalog-author".into(), path: format!("circulation/search-catalog?q={}", enc(tt.authors.split_whitespace().last().unwrap_or(""))), expect: 200 }
        } else if x < 0.42 {
            Query { kind: "catalog-subject-prefix".into(), path: format!("circulation/search-catalog?q={}", enc(&tt.subjects[0].to_lowercase().chars().take(5).collect::<String>())), expect: 200 }
        } else if x < 0.50 {
            Query { kind: "catalog-available-here".into(), path: format!("circulation/search-catalog?q={}&status=available&branches={}", enc(&word), enc(site.name)), expect: 200 }
        } else if x < 0.56 {
            Query { kind: "catalog-nearest".into(), path: format!("circulation/search-catalog?sort=distance,title&near={},{}", site.lat, site.lng), expect: 200 }
        } else if x < 0.66 {
            Query { kind: "titles-by-genre".into(), path: format!("cataloging/list-titles?genres={}&sort=-year,title", enc(tt.genre)), expect: 200 }
        } else if x < 0.74 {
            Query { kind: "title-by-isbn".into(), path: format!("cataloging/get-title-by-isbn?isbn={}", tt.isbn), expect: 200 }
        } else if x < 0.84 {
            let r = qr.pick(&readers);
            Query { kind: "loans-of-reader".into(), path: format!("circulation/list-loans?readerId=${}", r.key), expect: 200 }
        } else if x < 0.90 {
            Query { kind: "readers-page".into(), path: format!("members/list-readers?page={}", 1 + qr.below(readers.len().div_ceil(25) as u64)), expect: 200 }
        } else if x < 0.95 {
            let r = qr.pick(&readers);
            Query { kind: "reader-by-card".into(), path: format!("members/get-reader-by-card?cardNumber={}", if r.card.is_empty() { "MS-000000".into() } else { r.card.clone() }), expect: 200 }
        } else if x < 0.98 {
            Query { kind: "fines-outstanding".into(), path: "fines/list-fines?status=outstanding".into(), expect: 200 }
        } else {
            Query { kind: "bad-parameter".into(), path: "circulation/search-catalog?sort=distance,title".into(), expect: 400 }
        });
    }

    let entities = BTreeMap::from([
        ("titles".into(), titles.len() as u64),
        ("copies".into(), copies.len() as u64),
        ("readers".into(), readers.len() as u64),
        ("loans".into(), n_loans),
        ("fees".into(), fee_ix as u64),
    ]);
    Draft {
        description: format!("A city library: {} titles and {} copies in three branches, {} readers, about {n_loans} check-outs with renewals (a third one refused), reservations, reminder mails, overdue fees paid by signed webhook.", titles.len(), copies.len(), readers.len()),
        entities,
        commands: tl.finish(),
        queries,
        checks,
        observers: Observers {
            timer_query: Some("circulation/list-loans?statuses=reminded".into()),
            timer_page_size: Some(100),
            timer_more_queries: vec!["circulation/list-loans?statuses=overdue".into()],
            timer_key: vec!["copyId".into(), "readerId".into()],
        },
    }
}

#[cfg(test)]
mod tests {
    use crate::workload::Cmd;
    use std::collections::HashMap;

    fn commands() -> Vec<Cmd> {
        crate::apps::generate("library", 0.25, 1).unwrap().commands
    }

    /// Per key, in workload order: what each command waits on, and its kind.
    fn by_key(cmds: &[Cmd]) -> HashMap<&str, Vec<&Cmd>> {
        let mut m: HashMap<&str, Vec<&Cmd>> = HashMap::new();
        for c in cmds {
            m.entry(c.key.as_str()).or_default().push(c);
        }
        m
    }

    #[test]
    fn a_catalog_wait_for_a_copy_back_from_a_loan_first_waits_for_the_return() {
        let cmds = commands();
        let mut checked = 0;
        for list in by_key(&cmds).values() {
            for (i, c) in list.iter().enumerate() {
                let catalog_back = c.resolve.as_ref().is_some_and(|r| r.query.starts_with("circulation/search-catalog") && (r.query.contains("status=available") || r.query.contains("status=on-hold")));
                if !catalog_back {
                    continue;
                }
                checked += 1;
                let prev = i.checked_sub(1).map(|j| list[j].kind.as_str());
                assert_eq!(prev, Some("await-returned"), "#{} {} waits on the catalog alone, a stale row from before the loan passes it", c.seq, c.kind);
            }
        }
        assert!(checked > 100, "only {checked} catalog waits");
        let withdraws = cmds.iter().filter(|c| c.kind == "withdraw-copy" && c.expect == 200).count();
        assert!(withdraws > 0);
        assert!(cmds.iter().filter(|c| c.kind == "withdraw-copy").all(|c| c.resolve.is_none()), "a withdraw must not carry a catalog wait of its own");
    }

    #[test]
    fn a_titles_extra_copies_are_added_only_after_its_first_copy_is_captured() {
        let cmds = commands();
        let keys = by_key(&cmds);
        let mut n = 0;
        for c in cmds.iter().filter(|c| c.kind == "add-copy") {
            let list = &keys[c.key.as_str()];
            let first = list.iter().position(|x| x.kind == "await-first-copy").expect("an add-copy runs on its title's key");
            let i = list.iter().position(|x| x.seq == c.seq).unwrap();
            assert!(first < i, "#{}: an extra copy before the first one is captured can be caught as the first", c.seq);
            n += 1;
        }
        assert!(n > 100);
    }

    #[test]
    fn the_on_loan_wait_starts_only_once_its_loan_is_listed() {
        let cmds = commands();
        let keys = by_key(&cmds);
        let mut n = 0;
        for c in cmds.iter().filter(|c| c.kind == "await-on-loan") {
            let list = &keys[c.key.as_str()];
            let i = list.iter().position(|x| x.seq == c.seq).unwrap();
            assert!(i > 0 && list[i - 1].kind == "await-loan-listed", "#{}: on its own it can pass on the previous loan's on-loan row", c.seq);
            n += 1;
        }
        assert!(n > 100);
    }

    #[test]
    fn every_tracked_timer_has_a_due_row_and_an_await_that_witnesses_it() {
        let cmds = commands();
        let timers: Vec<String> = cmds
            .iter()
            .filter_map(|c| match &c.track {
                Some(crate::workload::Track::Timer { id, due, .. }) => {
                    assert!(due.is_some(), "#{}: a past remind date is due when the loan shows, not at the answer", c.seq);
                    Some(id.clone())
                }
                _ => None,
            })
            .collect();
        assert!(timers.len() > 50);
        for id in &timers {
            assert!(cmds.iter().any(|c| c.resolve.as_ref().and_then(|r| r.witness.as_ref()) == Some(id)), "timer {id} has no await witnessing it");
        }
    }
}
