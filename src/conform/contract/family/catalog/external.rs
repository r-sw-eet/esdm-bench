//! External systems (0010) and outbound handlers (1002 section 16).

use super::super::*;
use super::lab::{Ans, Found, Lab, StoredEvent};
use crate::client::hmac_hex;
use crate::mock::{Behaviour, Call, ELSEWHERE};

const HANDLER: &str = "handler_send_welcome_mail_1";
const HOOK: &str = "hooks/psp/payment-settled";

/// Lists a company whose mail address no other check uses: (its id, the address).
async fn list_company(lab: &Lab<'_>, f: &mut Found) -> Option<(String, String)> {
    let id = format!("c{}", lab.tag());
    let mail = format!("{id}@example.org");
    let a = lab.request("POST", "listing/list-company", &[], Some(&json!({ "id": id, "name": "Firma", "email": mail }).to_string()), Duration::from_secs(20)).await;
    f.setup("list-company", &a).then_some((id, mail))
}

async fn wait_calls(lab: &Lab<'_>, mail: &str, n: usize, secs: u64) -> Vec<Call> {
    lab.until(secs, async || Some(lab.calls(mail)).filter(|l| l.len() >= n)).await.unwrap_or_else(|| lab.calls(mail))
}

fn key_of(c: &Call) -> String {
    c.headers.get("idempotency-key").cloned().unwrap_or("none".into())
}

fn keys(l: &[Call]) -> BTreeSet<String> {
    l.iter().map(key_of).collect()
}

async fn running(lab: &Lab<'_>, f: &mut Found, when: &str, secs: u64) {
    let e = lab.wait_state(HANDLER, "running", secs).await;
    f.want(e["state"] == "running", &format!("{HANDLER} {when}"), &format!("running within {secs} s"), &e);
}

// blueprint-test: P0010.outbound-call-is-sent-as-wired
pub async fn sent_as_wired(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    lab.hold_next(1);
    let t = Instant::now();
    let Some((id, mail)) = list_company(lab, &mut f).await else { return f.done() };
    let secs = t.elapsed().as_secs_f64();
    let first = wait_calls(lab, &mail, 1, 60).await;
    f.want(secs < 8.0, "list-company while the mail provider does not answer", "200 at once", format!("200 after {secs:.1} s"));
    match first.first() {
        None => f.want(false, "the mock", "a call within 60 s", "none"),
        Some(c) => {
            f.want(c.system == "postbox" && c.method == "POST" && c.path == "/smtp/email", "the call", "POST /smtp/email of postbox", format!("{} {} of {}", c.method, c.path, c.system));
            f.eq("its body", json!({ "to": mail, "templateId": 12 }), &serde_json::from_str(&c.body).unwrap_or(Value::Null));
            let key = lab.role("worker")?.env.get("POSTBOX_API_KEY").cloned();
            f.same("its header api-key is the value of POSTBOX_API_KEY", true, key.is_some() && c.headers.get("api-key") == key.as_ref());
            f.want(c.headers.get("content-type").is_some_and(|t| t.starts_with("application/json")), "its Content-Type", "application/json", format!("{:?}", c.headers.get("content-type")));
            let worker = inspect(&lab.c("worker")?, "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}");
            f.same("its sender is the worker", worker, c.peer.clone());
        }
    }
    // The held call is still open and the handler `running`, so the cursor says when it is over.
    let at = lab.wait_events("listed", &id, 1, 60).await?.first().map_or(i64::MAX, StoredEvent::position);
    let over = lab.until(60, async || lab.cursor(HANDLER).ok().flatten().filter(|p| *p >= at)).await;
    f.want(over.is_some(), "the cursor of the handler once the provider answers", "past the event within 60 s", format!("{:?}", lab.cursor(HANDLER)?));
    running(lab, &mut f, "afterwards", 60).await;
    f.done()
}

/// Posts a raw body to the webhook; `sign` signs it, another text is sent as the signature, None sends none.
async fn hook(lab: &Lab<'_>, body: &str, signature: Option<&str>) -> Ans {
    let good = hmac_hex(lab.cx.api.secret.as_bytes(), body.as_bytes());
    let headers: Vec<(&str, &str)> = signature.map(|s| ("X-Signature", if s == "sign" { good.as_str() } else { s })).into_iter().collect();
    lab.request("POST", HOOK, &headers, Some(body), Duration::from_secs(20)).await
}

// blueprint-test: P0010.first-inbound-answer-stays
pub async fn first_answer_stays(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let count = || lab.docs("inbound_calls", json!({})).map(|l| l.len());
    let before = count()?;
    let id = format!("p{}", lab.tag());
    let body = json!({ "paymentId": id, "amount": 200 }).to_string();
    let (a, b) = (hook(lab, &body, Some("sign")).await, hook(lab, &body, Some("sign")).await);
    f.want(a.status == 200, "the first call", "200", a.show());
    f.want(b.status == a.status && b.body == a.body, "the repeated call", &format!("the same answer, {}", a.show()), b.show());
    f.same("documents the call adds to app.inbound_calls", 1, count()? - before);
    f.same("settled events", 1, lab.events_of("settled", &id).await?.len());
    f.done()
}

// blueprint-test: P0010.inbound-body-maps-to-the-command
pub async fn body_maps(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let id = format!("p{}", lab.tag());
    let a = hook(lab, &json!({ "paymentId": id, "amount": 200, "colour": "red" }).to_string(), Some("sign")).await;
    f.want(a.status == 200, "the signed call", "200", a.show());
    let e = lab.events_of("settled", &id).await?;
    let p = e.first().map(|e| e.payload.clone()).unwrap_or(Value::Null);
    f.want(p["id"] == id.as_str() && p["amount"] == 200 && p.get("colour").is_none(), "the stored settled event", &format!("id {id}, amount 200, no colour"), &p);
    f.done()
}

// blueprint-test: S2-errors.webhook-refusals-have-their-codes
pub async fn webhook_refusals(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let before = lab.events().await?.len();
    f.refusal("a body that is not JSON without a signature", &hook(lab, "firm(", None).await, 401, "UNAUTHORIZED", "UNAUTHORIZED");
    f.refusal("a wrong signature", &hook(lab, "{\"paymentId\":\"p\",\"amount\":1}", Some(&"0".repeat(64))).await, 401, "UNAUTHORIZED", "UNAUTHORIZED");
    let a = hook(lab, "firm(", Some("sign")).await;
    f.want(a.status == 400 && a.error() == "INVALID_INPUT" && !a.message().is_empty() && !a.code().is_empty(), "the signed body `firm(`", "400 {error: INVALID_INPUT, message, details: {errorCode}}", a.show());
    f.same("stored events", before, lab.events().await?.len());
    f.done()
}

// blueprint-test: R7-11.inbound-body-that-is-not-json
pub async fn not_json(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let before = lab.events().await?.len();
    for (what, body) in [("the signed body `{\"paymentId\":`", "{\"paymentId\":"), ("a signed empty body", "")] {
        f.refusal(what, &hook(lab, body, Some("sign")).await, 400, "INVALID_INPUT", "INVALID_BODY");
    }
    f.same("stored events", before, lab.events().await?.len());
    f.done()
}

// blueprint-test: P1002-16.idempotency-key-is-handler-event-index
pub async fn idempotency_key(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    lab.mock(Behaviour::Status(500));
    let Some((id, mail)) = list_company(lab, &mut f).await else { return f.done() };
    wait_calls(lab, &mail, 1, 60).await;
    lab.mock(Behaviour::Normal);
    let l = wait_calls(lab, &mail, 2, 60).await;
    let e = lab.wait_events("listed", &id, 1, 60).await?.first().map(|e| e.id.clone()).unwrap_or_default();
    f.want(l.len() >= 2, "calls after a first 500", "at least 2", l.len());
    f.same("Idempotency-Key of every call", BTreeSet::from([format!("{HANDLER}:{e}:0")]), keys(&l));
    running(lab, &mut f, "afterwards", 60).await;
    f.done()
}

// blueprint-test: P1002-16.killed-call-repeats-its-key
pub async fn killed_call(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    lab.hold_next(1);
    let Some((_, mail)) = list_company(lab, &mut f).await else { return f.done() };
    let first = wait_calls(lab, &mail, 1, 60).await;
    f.same("calls before the kill", 1, first.len());
    docker(&["kill", &lab.c("worker")?])?;
    lab.start("worker").await?;
    let l = wait_calls(lab, &mail, 2, 60).await;
    running(lab, &mut f, "after the restart", 60).await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    f.same("calls 5 s after the repeated one", 2, lab.calls(&mail).len());
    f.want(l.len() == 2 && keys(&l).len() == 1 && key_of(&l[0]).starts_with(HANDLER), "Idempotency-Key of both calls", "the same", format!("{:?}", l.iter().map(key_of).collect::<Vec<_>>()));
    f.done()
}

// blueprint-test: P1002-16.unanswered-call-is-retried-uncounted
pub async fn unanswered(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    lab.mock(Behaviour::Silent);
    let Some((_, mail)) = list_company(lab, &mut f).await else { return f.done() };
    let (t, mut seen) = (Instant::now(), BTreeSet::new());
    while t.elapsed() < Duration::from_secs(30) || (t.elapsed() < Duration::from_secs(90) && !seen.contains("retrying with attempts 0")) {
        let e = lab.sub(HANDLER).await;
        seen.insert(format!("{} with attempts {}", e["state"].as_str().unwrap_or("missing"), e.get("attempts").unwrap_or(&json!(0))));
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    f.want(seen.contains("retrying with attempts 0") && seen.iter().all(|s| ["retrying with attempts 0", "running with attempts 0"].contains(&s.as_str())), &format!("{HANDLER} without an answer"), "retrying with attempts 0", format!("{seen:?}"));
    let silent = lab.calls(&mail).len();
    lab.mock(Behaviour::Status(201));
    let l = wait_calls(lab, &mail, silent + 1, 60).await;
    f.want(l.len() > silent, "the mail once the receiver answers 201", "delivered within 60 s", "no further call");
    running(lab, &mut f, "afterwards", 60).await;
    lab.mock(Behaviour::Normal);
    f.done()
}

// blueprint-test: P1002-16.answered-error-halts-at-three
pub async fn answered_error(lab: &Lab<'_>) -> Result<Outcome> {
    let mut f = Found::default();
    for code in [500, 400] {
        lab.shared().await?;
        lab.mock(Behaviour::Status(code));
        let Some((id, mail)) = list_company(lab, &mut f).await else { return f.done() };
        let what = format!("with {code}");
        let h = lab.wait_state(HANDLER, "halted", 60).await;
        let e = lab.wait_events("listed", &id, 1, 60).await?.first().map(|e: &StoredEvent| e.id.clone()).unwrap_or_default();
        f.want(h["state"] == "halted" && h["attempts"] == 3 && h["event"]["id"] == e.as_str(), &format!("{what}: {HANDLER}"), &format!("halted at event {e} with attempts 3"), &h);
        let l = lab.calls(&mail);
        f.same(&format!("{what}: requests until the halt"), 6, l.len());
        f.same(&format!("{what}: different Idempotency-Keys"), 1, keys(&l).len());
        lab.mock(Behaviour::Status(201));
        let o = lab.ops(&["retry", HANDLER]);
        f.want(o.code == 0, &format!("{what}: `ops retry {HANDLER}`"), "exit 0", format!("{}: {}", o.code, o.text));
        running(lab, &mut f, &format!("{what}, after `ops retry`"), 60).await;
        wait_calls(lab, &mail, l.len() + 1, 60).await;
        tokio::time::sleep(Duration::from_secs(2)).await;
        let after = lab.calls(&mail);
        f.same(&format!("{what}: requests after `ops retry`"), 1, after.len() - l.len());
        f.want(keys(&after).len() == 1 && !keys(&after).contains("none"), &format!("{what}: Idempotency-Key of all requests"), "one and the same", format!("{:?}", keys(&after)));
        lab.mock(Behaviour::Normal);
        lab.settle().await;
    }
    f.done()
}

// blueprint-test: R10-5.redirect-is-not-followed
pub async fn redirect(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let before = lab.calls_to(ELSEWHERE).len();
    lab.mock(Behaviour::Redirects);
    let Some((id, mail)) = list_company(lab, &mut f).await else { return f.done() };
    let h = lab.wait_state(HANDLER, "halted", 60).await;
    let e = lab.wait_events("listed", &id, 1, 60).await?.first().map(|e| e.id.clone()).unwrap_or_default();
    f.want(h["state"] == "halted" && h["attempts"] == 3 && h["event"]["id"] == e.as_str(), HANDLER, &format!("halted at event {e} with attempts 3"), &h);
    f.want(h["error"].as_str().is_some_and(|t| t.ends_with("POST /smtp/email: HTTP 308")), "its error", "a text that ends with `POST /smtp/email: HTTP 308`", &h["error"]);
    let asked = lab.calls(&mail).iter().filter(|c| c.system == "postbox").count();
    f.want(asked >= 5, "calls answered with 301, 302, 303, 307 and 308", "at least 5", asked);
    let caught: Vec<String> = lab.calls_to(ELSEWHERE).iter().skip(before).map(|c| format!("{} {} with the body `{}`", c.method, c.path, c.body)).collect();
    f.want(caught.is_empty(), "requests at the address of the redirect", "none", format!("{}: {}", caught.len(), caught.join("; ")));
    lab.mock(Behaviour::Status(201));
    if h["state"] == "halted" {
        let o = lab.ops(&["retry", HANDLER]);
        f.want(o.code == 0, &format!("`ops retry {HANDLER}`"), "exit 0", format!("{}: {}", o.code, o.text));
    }
    running(lab, &mut f, "once the receiver answers 201", 60).await;
    // `running` is shown before the repaired event went out.
    f.want(wait_calls(lab, &mail, asked + 1, 60).await.len() > asked, "the mail once the receiver answers 201", "sent within 60 s", "no further call");
    lab.mock(Behaviour::Normal);
    f.done()
}

// blueprint-test: R10-8.webhook-repeat-is-known-to-the-event-store
pub async fn webhook_repeat(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    for round in 1..=3 {
        // external-systems creates a payment, library changes a stored fine.
        let (path, body, event, id) = if lab.cx.app == "library" {
            let Some(reader) = super::runtime::active_reader(lab, &mut f).await else { return f.done() };
            let Some(fine) = super::runtime::charge(lab, &mut f, &reader).await else { return f.done() };
            ("hooks/payments/fee-paid", json!({ "reference": fine, "paidOn": "2026-03-01" }), "fine-paid", fine)
        } else {
            let id = format!("p{}", lab.tag());
            (HOOK, json!({ "paymentId": id, "amount": 200 }), "settled", id)
        };
        let body = body.to_string();
        let signature = ("X-Signature".to_string(), hmac_hex(lab.cx.api.secret.as_bytes(), body.as_bytes()));
        let call = || (path.to_string(), body.clone(), Some(signature.clone()));
        let same = |l: &[Ans]| l.iter().all(|a| a.status == 200 && a.body == l[0].body);
        let show = |l: &[Ans]| l.iter().map(Ans::show).collect::<BTreeSet<_>>().into_iter().collect::<Vec<_>>().join("; ");
        let mut l = lab.at_once_with((0..8).map(|_| call()).collect()).await;
        f.want(same(&l), &format!("round {round}: one webhook eight times at once"), "8 x 200 with one body", show(&l));
        f.same(&format!("round {round}: {event} events"), 1, lab.events_of(event, &id).await?.len());
        lab.js("d.getCollectionNames().filter(n => /inbound/.test(n)).forEach(n => d.getCollection(n).deleteMany({})); print('{}')")?;
        l.extend(lab.at_once_with(vec![call()]).await);
        f.want(same(&l), &format!("round {round}: the same webhook when the read store has forgotten it"), "200 with the same body", l[8].show());
        f.same(&format!("round {round}: {event} events afterwards"), 1, lab.events_of(event, &id).await?.len());
    }
    f.done()
}

// blueprint-test: R11-7.overloaded-receiver-is-transient
pub async fn overloaded(lab: &Lab<'_>) -> Result<Outcome> {
    const REFUSALS: usize = 12;
    lab.shared().await?;
    let mut f = Found::default();
    lab.mock(Behaviour::Overloaded(REFUSALS));
    let Some((_, mail)) = list_company(lab, &mut f).await else { return f.done() };
    let seen = Arc::new(Mutex::new(BTreeSet::new()));
    let s = seen.clone();
    let calls = lab
        .until(240, async || {
            let e = lab.sub(HANDLER).await;
            s.lock().unwrap().insert(format!("{} with attempts {}", e["state"].as_str().unwrap_or("missing"), e.get("attempts").unwrap_or(&json!(0))));
            Some(lab.calls(&mail)).filter(|l| l.len() > REFUSALS || e["state"] == "halted")
        })
        .await
        .unwrap_or_else(|| lab.calls(&mail));
    let seen = seen.lock().unwrap().clone();
    f.want(seen.contains("retrying with attempts 0") && seen.iter().all(|s| ["retrying with attempts 0", "running with attempts 0"].contains(&s.as_str())), &format!("{HANDLER} while the receiver answers 429, 502, 503 and 504"), "retrying with attempts 0", format!("{seen:?}"));
    f.same("calls until the receiver takes one", REFUSALS + 1, calls.len());
    f.want(keys(&calls).len() == 1 && !keys(&calls).contains("none"), "Idempotency-Key of all calls", "one and the same", format!("{:?}", keys(&calls)));
    running(lab, &mut f, "after the 201", 60).await;
    f.same("calls in all", REFUSALS + 1, lab.calls(&mail).len());
    lab.mock(Behaviour::Normal);
    f.done()
}

// blueprint-test: R11-12.stopped-worker-sends-nothing-twice
pub async fn stopped_worker(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let worker = lab.c("worker")?;
    lab.mock(Behaviour::Slow(3000));
    let listed = lab.at_once((0..3).map(|_| ("listing/list-company".to_string(), { let t = lab.tag(); json!({ "id": format!("c{t}"), "name": "Firma", "email": format!("c{t}@example.org") }) })).collect()).await;
    if let Some(a) = listed.iter().find(|a| !a.ok()) {
        f.setup("list-company", a);
        return f.done();
    }
    let mails: Vec<String> = listed.iter().map(|a| format!("{}@example.org", a.id())).collect();
    let counts = || mails.iter().map(|m| lab.calls(m).len()).collect::<Vec<_>>();
    lab.until(60, async || counts().iter().all(|n| *n == 1).then_some(())).await;
    f.same("setup: calls for each of the three companies before the stop", vec![1, 1, 1], counts());
    let (code, secs) = lab.end(&worker).await?;
    f.want(code == 0 && secs <= 20.0, "the worker on SIGTERM while three calls run", "exit 0 within 20 s (8 s, and the time to close its stores)", format!("exit {code} after {secs:.1} s"));
    lab.mock(Behaviour::Normal);
    lab.start("worker").await?;
    let Some((id, _)) = list_company(lab, &mut f).await else { return f.done() };
    let at = lab.wait_events("listed", &id, 1, 60).await?.first().map_or(i64::MAX, StoredEvent::position);
    let past = lab.until(90, async || lab.cursor(HANDLER).ok().flatten().filter(|p| *p >= at)).await;
    f.want(past.is_some(), "the cursor of the handler after the restart", &format!("at {at} within 90 s"), format!("{:?}", lab.cursor(HANDLER)?));
    f.same("calls for each of the three companies in all", vec![1, 1, 1], counts());
    f.done()
}
