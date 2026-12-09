//! Dynamic consistency boundaries (0007): one winner per key, and no loser without its reason.

use super::super::*;
use super::lab::{Ans, Found, Lab};

const REGISTER: &str = "identity/register-user";
const REMOVE: &str = "identity/remove-user";
const TAKEN: &str = "register-user breaks at-most-one-user of one-user-per-email";

fn user(email: &str) -> Value {
    json!({ "email": email, "name": "Wettlauf" })
}

fn invariant(a: &Ans, message: &str) -> bool {
    a.status == 409 && a.code() == "INVARIANT_VIOLATION" && a.message() == message
}

/// The answers as `count x status code message`.
fn tally(answers: &[Ans]) -> String {
    let mut n: BTreeMap<String, usize> = BTreeMap::new();
    for a in answers {
        *n.entry(if a.ok() { "200".to_string() } else { format!("{} {} {}", a.status, a.code(), brief(if a.message().is_empty() { &a.raw } else { a.message() }, 80)) }).or_default() += 1;
    }
    let slowest = answers.iter().filter(|a| a.status != 0).map(|a| a.secs).fold(0.0, f64::max);
    format!("{} (slowest answer {slowest:.2} s)", n.into_iter().map(|(k, v)| format!("{v} x {k}")).collect::<Vec<_>>().join("; "))
}

fn wins(answers: &[Ans]) -> usize {
    answers.iter().filter(|a| a.ok()).count()
}

async fn registered(lab: &Lab<'_>) -> Result<BTreeMap<String, usize>> {
    let mut n = BTreeMap::new();
    for e in lab.events().await?.iter().filter(|e| e.is("registered")) {
        *n.entry(e.payload["email"].as_str().unwrap_or("").to_string()).or_default() += 1;
    }
    Ok(n)
}

// blueprint-test: S3-boundary.one-holder-per-key
pub async fn one_holder(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let t = lab.tag();
    let (a, b) = (format!("a{t}@x"), format!("b{t}@x"));
    let first = lab.post(REGISTER, user(&a)).await;
    f.want(first.ok(), "the first registration of a", "200", first.show());
    let second = lab.post(REGISTER, user(&a)).await;
    let details = json!({ "errorCode": "INVARIANT_VIOLATION", "command": "register-user", "boundary": "one-user-per-email", "invariant": "at-most-one-user" });
    f.want(second.status == 409 && second.message() == TAKEN && second.body["details"] == details, "the second registration of a", &format!("409 `{TAKEN}` with details {details}"), second.show());
    let other = lab.post(REGISTER, user(&b)).await;
    f.want(other.ok(), "the registration of b", "200", other.show());
    let gone = lab.post(REMOVE, json!({ "id": first.id() })).await;
    f.want(gone.ok(), "the removal of the first", "200", gone.show());
    let again = lab.post(REGISTER, user(&a)).await;
    f.want(again.ok(), "the registration of a after the removal", "200", again.show());
    f.done()
}

// blueprint-test: S3-boundary.racing-writers-one-wins
pub async fn one_wins(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let mut mails = Vec::new();
    for round in 0..20 {
        let mail = format!("race{}@x", lab.tag());
        let l = lab.at_once((0..16).map(|_| (REGISTER.to_string(), user(&mail))).collect()).await;
        let good = l.iter().all(|a| a.ok() || (a.status == 409 && ["INVARIANT_VIOLATION", "CONCURRENT_WRITE"].contains(&a.code())));
        f.want(wins(&l) == 1 && good, &format!("16 registrations of one address, round {}", round + 1), "1 x 200, 15 x 409 INVARIANT_VIOLATION or CONCURRENT_WRITE", tally(&l));
        mails.push(mail);
    }
    let n = registered(lab).await?;
    for m in mails {
        f.same(&format!("registered events of {m}"), 1, n.get(&m).copied().unwrap_or(0));
    }
    f.done()
}

async fn race_different_keys(lab: &Lab<'_>, rounds: usize, f: &mut Found) {
    for round in 1..=rounds {
        if f.proven(round) {
            break;
        }
        let t = lab.tag();
        let l = lab.at_once((0..32).map(|i| (REGISTER.to_string(), user(&format!("d{t}.{i}@x")))).collect()).await;
        f.want(wins(&l) == 32, &format!("32 registrations of 32 addresses, round {round}"), "32 x 200", tally(&l));
    }
}

async fn race_eight_keys(lab: &Lab<'_>, rounds: usize, f: &mut Found) -> Result<()> {
    let mut mails = Vec::new();
    for round in 1..=rounds {
        if f.proven(round) {
            break;
        }
        let t = lab.tag();
        let keys: Vec<String> = (0..8).map(|k| format!("k{t}.{k}@x")).collect();
        let l = lab.at_once((0..64).map(|i| (REGISTER.to_string(), user(&keys[i % 8]))).collect()).await;
        let per_key = (0..8).all(|k| l.iter().skip(k).step_by(8).filter(|a| a.ok()).count() == 1);
        let lost = l.iter().filter(|a| invariant(a, TAKEN)).count();
        f.want(per_key && lost == 56, &format!("64 registrations of 8 addresses, round {round}"), &format!("one 200 per address and 56 x 409 INVARIANT_VIOLATION `{TAKEN}`"), tally(&l));
        mails.extend(keys);
    }
    let n = registered(lab).await?;
    let wrong: Vec<String> = mails.iter().filter(|m| n.get(*m) != Some(&1)).map(|m| format!("{m}: {}", n.get(m).copied().unwrap_or(0))).collect();
    f.want(wrong.is_empty(), "registered events", "one per address", wrong.join(", "));
    Ok(())
}

async fn race_removals(lab: &Lab<'_>, rounds: usize, f: &mut Found) -> Result<()> {
    let message = "remove-user is not allowed while \"removed\"";
    let mut ids = Vec::new();
    for round in 1..=rounds {
        if f.proven(round) {
            break;
        }
        let u = lab.post(REGISTER, user(&format!("r{}@x", lab.tag()))).await;
        if !f.setup("register-user", &u) {
            return Ok(());
        }
        let l = lab.at_once((0..8).map(|_| (REMOVE.to_string(), json!({ "id": u.id() }))).collect()).await;
        let lost = l.iter().filter(|a| a.status == 409 && a.code() == "ILLEGAL_TRANSITION" && a.message() == message).count();
        f.want(wins(&l) == 1 && lost == 7, &format!("8 removals of one user, round {round}"), &format!("1 x 200 and 7 x 409 ILLEGAL_TRANSITION `{message}`"), tally(&l));
        ids.push(u.id());
    }
    let events = lab.events().await?;
    for id in ids {
        f.same(&format!("removed events of {id}"), 1, events.iter().filter(|e| e.is("removed") && e.of(&id)).count());
    }
    Ok(())
}

async fn race_freed_address(lab: &Lab<'_>, rounds: usize, f: &mut Found) -> Result<()> {
    for round in 1..=rounds {
        if f.proven(round) {
            break;
        }
        let mail = format!("f{}@x", lab.tag());
        let u = lab.post(REGISTER, user(&mail)).await;
        if !f.setup("register-user", &u) {
            return Ok(());
        }
        let mut cmds = vec![(REMOVE.to_string(), json!({ "id": u.id() }))];
        cmds.extend((0..8).map(|_| (REGISTER.to_string(), user(&mail))));
        let mut l = lab.at_once(cmds).await;
        let removal = l.remove(0);
        let what = format!("round {round}");
        f.want(removal.ok(), &format!("{what}: the removal"), "200", removal.show());
        let won = wins(&l);
        f.want(won <= 1 && l.iter().all(|a| a.ok() || invariant(a, TAKEN)), &format!("{what}: 8 registrations of the freed address"), "at most 1 x 200, the others 409 INVARIANT_VIOLATION", tally(&l));
        f.same(&format!("{what}: registered events of the address"), 1 + won, registered(lab).await?.get(&mail).copied().unwrap_or(0));
        let last = lab.post(REGISTER, user(&mail)).await;
        let good = if won == 0 { last.ok() } else { invariant(&last, TAKEN) };
        f.want(good, &format!("{what}: a registration afterwards"), if won == 0 { "200" } else { "409 INVARIANT_VIOLATION" }, last.show());
    }
    Ok(())
}

async fn race_renewals(lab: &Lab<'_>, rounds: usize, f: &mut Found) -> Result<()> {
    let message = "renew-loan breaks two-renewals of at-most-two-renewals";
    for round in 1..=rounds {
        if f.proven(round) {
            break;
        }
        let Some(loan) = super::process::open_loan(lab, f, super::process::FAR).await else { return Ok(()) };
        let l = lab.at_once((1..=8).map(|d| ("circulation/renew-loan".to_string(), json!({ "id": loan, "remindAt": format!("2099-03-{d:02}T08:00:00.000Z"), "dueAt": format!("2099-04-{d:02}T08:00:00.000Z") }))).collect()).await;
        let lost = l.iter().filter(|a| invariant(a, message)).count();
        f.want(wins(&l) == 2 && lost == 6, &format!("8 renewals of one loan, round {round}"), &format!("2 x 200 and 6 x 409 INVARIANT_VIOLATION `{message}`"), tally(&l));
        f.same(&format!("loan-renewed events, round {round}"), 2, lab.events_of("loan-renewed", &loan).await?.len());
    }
    Ok(())
}

// blueprint-test: P0007-4.writers-on-different-keys-all-win
pub async fn different_keys(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    race_different_keys(lab, 5, &mut f).await;
    f.done()
}

// blueprint-test: P0007-4.each-of-eight-keys-has-one-winner
pub async fn eight_keys(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    race_eight_keys(lab, 5, &mut f).await?;
    f.done()
}

// blueprint-test: P0007-4.one-of-eight-removals-wins
pub async fn removals(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    race_removals(lab, 5, &mut f).await?;
    f.done()
}

// blueprint-test: P0007-4.freed-address-is-taken-at-most-once
pub async fn freed_address(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    race_freed_address(lab, 5, &mut f).await?;
    f.done()
}

// blueprint-test: P0007-4.two-of-eight-renewals-win
pub async fn renewals(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    race_renewals(lab, 5, &mut f).await?;
    f.done()
}

// blueprint-test: P0007-4.races-hold-over-a-hundred-rounds
pub async fn hundred_rounds(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    if lab.cx.app == "library" {
        race_renewals(lab, 100, &mut f).await?;
        return f.done();
    }
    race_different_keys(lab, 100, &mut f).await;
    race_eight_keys(lab, 100, &mut f).await?;
    race_removals(lab, 100, &mut f).await?;
    race_freed_address(lab, 100, &mut f).await?;
    f.done()
}

// blueprint-test: R10-11.twenty-bookings-on-twenty-seats
pub async fn twenty_bookings(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let course = lab.post("enrolment/open-course", json!({ "title": format!("Kurs {}", lab.tag()), "seats": 20 })).await;
    if !f.setup("open-course", &course) {
        return f.done();
    }
    let seat = |student: String| ("enrolment/book-seat".to_string(), json!({ "course": course.id(), "student": student, "price": 0 }));
    let l = lab.at_once((1..=20).map(|i| seat(format!("s{i}"))).collect()).await;
    f.want(wins(&l) == 20, "20 bookings of 20 students at once", "20 x 200", tally(&l));
    let booked = async || lab.events().await.map(|l| l.iter().filter(|e| e.is("seat-booked") && e.payload["course"] == course.id().as_str()).count());
    f.same("stored bookings", 20, booked().await?);
    let (path, body) = seat("s21".into());
    let late = lab.post(&path, body).await;
    let message = "book-seat breaks no-more-students-than-seats of seats-of-a-course";
    f.want(invariant(&late, message), "one more booking", &format!("409 INVARIANT_VIOLATION `{message}`"), late.show());
    f.same("stored bookings afterwards", 20, booked().await?);
    f.done()
}

/// Keys that a store query misreads when it takes them for more than data; `${x}%_` and the two forms of ü included.
const KEYS: [&str; 18] = [
    "a\" || true || \"@x", "a\\@x", "a\\\"@x", "a\\\\@x", "a'@x", "a\n@x", "a\r@x", "a\t@x", "a\u{1}@x", "a\u{8}@x", "a\u{c}@x", "a\\n@x", "a\\u0041@x", "a${x}%_@x", "\u{fc}@x", "u\u{308}@x", "\u{1f600}@x", "a\u{2028}@x",
];

// blueprint-test: R10-15.every-character-of-a-key-is-data
pub async fn every_character(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let t = lab.tag();
    // `|| true ||` finds nothing to let through in an empty store.
    f.setup("register-user", &lab.post(REGISTER, user(&format!("{t}first@x"))).await);
    let mails: Vec<String> = KEYS.iter().map(|k| format!("{t}{k}")).collect();
    for m in &mails {
        let first = lab.post(REGISTER, user(m)).await;
        f.want(first.ok(), &format!("the first registration of {m:?}"), "200", first.show());
        let second = lab.post(REGISTER, user(m)).await;
        f.want(invariant(&second, TAKEN), &format!("the second registration of {m:?}"), &format!("409 INVARIANT_VIOLATION `{TAKEN}`"), second.show());
    }
    let n = registered(lab).await?;
    for m in &mails {
        f.same(&format!("registered events with the address {m:?}"), 1, n.get(m).copied().unwrap_or(0));
    }
    f.done()
}
