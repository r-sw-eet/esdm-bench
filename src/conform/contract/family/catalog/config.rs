//! Configuration errors, the boot and the schema the app makes (1002 section 11, R3-4, 1001 section 2).

use super::super::*;
use super::lab::{error_lines, plain, Found, Lab, OneOff, Wrong, WRONG_SECRET};

/// The lines of a log that speak of the configuration, else its last ones.
fn told(log: &str) -> String {
    let lines: Vec<&str> = log.lines().filter(|l| l.to_lowercase().contains("configuration error")).take(2).collect();
    if lines.is_empty() { log.lines().rev().take(6).collect::<Vec<_>>().join(" / ") } else { lines.join(" / ") }
}

/// Without `named` the log has the literal line of section 11 for the store the case starts with.
async fn expect_78(lab: &Lab<'_>, f: &mut Found, started: Vec<OneOff>, named: Option<(&str, &str, &str)>) {
    for (o, e) in lab.ended(started, 90).await {
        let what = format!("{} with {}", o.role, o.case);
        f.same(&format!("exit code of {what}"), Some(78), e.code);
        let (good, want) = match named {
            // Table names hold `eventstore`, so only the two spellings of a store's name count.
            Some((phrase, camel, spaced)) => (e.log.contains(phrase) && (e.log.contains(camel) || e.log.contains(spaced)), format!("{phrase} names the {spaced}").trim().to_string()),
            None => {
                let line = format!("configuration error: {}:", o.case.split(' ').next().unwrap_or(""));
                (e.log.contains(&line), format!("`{line} ...`"))
            }
        };
        f.want(good, &format!("log of {what}"), &want, told(&e.log));
        f.want(!e.log.contains(WRONG_SECRET), &format!("log of {what}"), "no secret", "the password or token");
    }
}

// blueprint-test: P1002-11.wrong-settings-exit-78
pub async fn wrong_settings(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let (es, rs) = (lab.event_store()?.name, lab.read_store()?.name);
    let mut cases = vec![
        ("eventStore login refused", Wrong::EventStoreLogin),
        ("eventStore host unknown", Wrong::Host(es)),
        ("readStore host unknown", Wrong::Host(rs)),
        ("readStore login refused", Wrong::ReadStoreLogin),
    ];
    if lab.is_pg() {
        cases.push(("eventStore database missing", Wrong::Database("no_such_database".into())));
    }
    for (case, wrong) in cases {
        let mut started = Vec::new();
        for role in ROLES {
            started.push(lab.one_off(role, case, &lab.wrong_env(&lab.role(role)?, &wrong)?, &[])?);
        }
        expect_78(lab, &mut f, started, None).await;
    }
    let a = lab.post("tasks/add-task", json!({ "title": "richtig" })).await;
    f.want(a.ok(), "the app with the right settings", "takes a command", a.show());
    f.done()
}

/// Every object of the database that is not the server's own, one per line.
fn objects(lab: &Lab<'_>) -> Result<BTreeSet<String>> {
    let own = "IN (SELECT oid FROM pg_namespace WHERE nspname !~ '^pg_' AND nspname <> 'information_schema')";
    let all = lab.sql(&format!(
        "SELECT 'relation ' || c.relname || ' ' || c.relkind::text || ' ' || coalesce(string_agg(a.attname || ' ' || format_type(a.atttypid, a.atttypmod), ', ' ORDER BY a.attnum), '') \
         FROM pg_class c LEFT JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped WHERE c.relnamespace {own} GROUP BY c.oid, c.relname, c.relkind \
         UNION ALL SELECT 'index ' || pg_get_indexdef(i.indexrelid) FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid WHERE c.relnamespace {own} \
         UNION ALL SELECT 'function ' || p.oid::regprocedure FROM pg_proc p WHERE p.pronamespace {own} \
         UNION ALL SELECT 'trigger ' || pg_get_triggerdef(oid) FROM pg_trigger WHERE NOT tgisinternal \
         UNION ALL SELECT 'extension ' || extname FROM pg_extension \
         UNION ALL SELECT 'schema ' || nspname FROM pg_namespace WHERE oid {own}"
    ))?;
    Ok(all.lines().map(String::from).collect())
}

// blueprint-test: P1002-11.clashing-schema-object-exits-78
pub async fn clashing_object(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let names = lab.sql("SELECT indexname FROM pg_indexes WHERE tablename = 'eventstore' ORDER BY indexname LIKE '%pkey', indexname")?;
    let Some(index) = names.lines().map(str::trim).find(|l| !l.is_empty()).map(String::from) else { bail!("the table eventstore has no index") };
    for (case, sql) in [
        (format!("another table with the index {index}"), format!("CREATE TABLE foreign_things (x int); CREATE INDEX \"{index}\" ON foreign_things (x)")),
        ("a table eventstore with other columns".to_string(), "CREATE TABLE eventstore (foo int)".to_string()),
    ] {
        lab.stores_only().await?;
        lab.sql(&sql)?;
        let before = objects(lab)?;
        let mut started = Vec::new();
        for role in ROLES {
            started.push(lab.one_off(role, &case, &BTreeMap::new(), &[])?);
        }
        expect_78(lab, &mut f, started, Some(("", "eventStore", "event store"))).await;
        let after = objects(lab)?;
        let changed: Vec<String> = before.difference(&after).map(|o| format!("gone: {o}")).chain(after.difference(&before).map(|o| format!("new: {o}"))).map(|o| brief(&o, 160)).collect();
        f.want(changed.is_empty(), &format!("the database with {case}"), "as it was", changed.join("; "));
    }
    f.done()
}

// blueprint-test: P1002-11.postgres-schema-is-made-twice
pub async fn schema_made_twice(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let a = lab.post("tasks/add-task", json!({ "title": "bleibt" })).await;
    f.setup("add-task", &a);
    lab.row("tasks/list-tasks", &a.id(), 60).await;
    for r in ROLES {
        lab.stop(r)?;
    }
    let since = now_stamp();
    for r in ROLES {
        lab.start(r).await?;
    }
    lab.ready().await?;
    f.want(lab.row("tasks/list-tasks", &a.id(), 60).await.is_some(), "the task after api and worker restarted", "still there", "gone");
    tokio::time::sleep(Duration::from_secs(2)).await;
    for r in ROLES {
        f.same(&format!("state of {r}"), "running".to_string(), inspect(&lab.c(r)?, "{{.State.Status}}"));
        let bad = error_lines(&plain(&logs_since(&lab.c(r)?, &since)));
        f.want(bad.is_empty(), &format!("log of {r} after the restart"), "no line of an error", bad.join(" / "));
    }
    f.done()
}

// blueprint-test: P1002-11.other-boot-failures-are-retried
pub async fn boot_is_retried(lab: &Lab<'_>) -> Result<Outcome> {
    let mut f = Found::default();
    lab.stores_only().await?;
    let stores = [lab.event_store()?.name, lab.read_store()?.name];
    let mut denies = Vec::new();
    for s in &stores {
        let d = lab.refuse_as(s);
        lab.stop(s)?;
        denies.push(d?);
    }
    let mut deaths = Deaths::watch(lab.cx.st)?;
    lab.up(&["api", "worker"]).await?;
    tokio::time::sleep(Duration::from_secs(10)).await;
    for (s, d) in stores.iter().zip(&denies) {
        lab.accept_again(s, d).await?;
    }
    let up = lab.ready().await;
    f.want(up.is_ok(), "the app once the stores are up", "healthy", up.err().map(|e| format!("{e:#}")).unwrap_or_default());
    for r in ROLES {
        let d = deaths.of(&lab.c(r)?)?;
        f.want(d.is_empty(), &format!("exits of {r} while the stores refused connections"), "none", format!("{d:?}"));
    }
    let a = lab.until(60, async || Some(lab.post("tasks/add-task", json!({ "title": "spät" })).await).filter(|a| a.ok())).await;
    f.want(a.is_some(), "add-task afterwards", "200", "none within 60 s");
    if up_again(lab).await {
        lab.keep();
    }
    f.done()
}

async fn up_again(lab: &Lab<'_>) -> bool {
    let l = lab.all_running(60).await;
    !l.is_empty() && l.iter().all(|e| e["state"] == "running")
}

// ---------------------------------------------------------------- a login that is refused later

/// Gives the event store another password or token and closes the open connections.
async fn change_event_store_login(lab: &Lab<'_>) -> Result<()> {
    let es = lab.event_store()?;
    match esdb_token(&es.command) {
        Some(t) => recreate(lab.cx.st, &es.name, Some((&t, WRONG_SECRET))).await,
        None => {
            let user = es.env.get("POSTGRES_USER").cloned().unwrap_or("app".into());
            lab.sql(&format!("ALTER USER \"{user}\" PASSWORD '{WRONG_SECRET}'"))?;
            lab.sql("SELECT count(pg_terminate_backend(pid)) FROM pg_stat_activity WHERE pid <> pg_backend_pid() AND client_addr IS NOT NULL").map(|_| ())
        }
    }
}

// blueprint-test: S3-app.health-shows-a-refused-credential
pub async fn refused_credential(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let rs = lab.read_store()?.name;
    // The compose file gives the read store no login, so the api gets one of its own.
    lab.js(&format!("db.getSiblingDB('admin').createUser({{user: 'ct', pwd: '{WRONG_SECRET}', roles: ['root']}}); print('{{}}')"))?;
    let api = lab.role("api")?;
    let env = lab.wrong_env(&api, &Wrong::ReadStoreLogin)?;
    std::fs::write(lab.cx.st.compose_dir.join("compose.ct.yaml"), serde_yaml::to_string(&json!({ "services": { "api": { "environment": env } } }))?)?;
    let up = |files: &[&str]| -> Result<()> {
        let mut args = vec!["compose", "-p", &lab.cx.st.project];
        files.iter().for_each(|x| args.extend(["-f", x]));
        args.extend(["up", "-d", "--no-deps", "api"]);
        let out = Command::new("docker").args(&args).current_dir(&lab.cx.st.compose_dir).output()?;
        if !out.status.success() {
            bail!("recreate the api: {}", brief(&String::from_utf8_lossy(&out.stderr), 300));
        }
        Ok(())
    };
    let status = async |key: &str, want: &str| {
        let path = format!("/status/{key}");
        let hit = lab.until(60, async || Some(lab.health().await).filter(|h| h.status == 200 && h.body.pointer(&path).and_then(Value::as_str) == Some(want))).await;
        match hit {
            Some(h) => h,
            None => lab.health().await,
        }
    };
    up(&["compose.bench.yaml", "compose.ct.yaml"])?;
    let h = status("readStore", "OK").await;
    f.want(h.body["status"]["readStore"] == "OK", "setup: /health with a login at the read store", "readStore OK", h.show());
    lab.js("db.getSiblingDB('admin').changeUserPassword('ct', 'another-password'); print('{}')")?;
    docker(&["restart", "-t", "30", &lab.c(&rs)?])?;
    wait_service_up(lab.cx.st, &rs, Duration::from_secs(60)).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let h = status("readStore", "ERROR").await;
    f.want(h.status == 200 && h.body["status"]["readStore"] == "ERROR" && h.body["status"]["eventStore"] == "OK", "/health after the password of the read store changed", "200 with readStore ERROR and eventStore OK", h.show());
    up(&["compose.bench.yaml"])?;
    let h = status("readStore", "OK").await;
    f.want(h.body["status"]["readStore"] == "OK", "setup: /health with the old settings again", "readStore OK", h.show());
    change_event_store_login(lab).await?;
    lab.record("login changed", json!(chrono::Utc::now().timestamp_millis()));
    let h = status("eventStore", "ERROR").await;
    f.want(h.status == 200 && h.body["status"]["eventStore"] == "ERROR" && h.body["status"]["readStore"] == "OK", "/health after the login of the event store changed", "200 with eventStore ERROR and readStore OK", h.show());
    lab.leave_at("login changed");
    f.done()
}

// blueprint-test: P1002-11.configuration-error-after-boot-halts
pub async fn error_after_boot(lab: &Lab<'_>) -> Result<Outcome> {
    let mut f = Found::default();
    if !lab.at("login changed") {
        lab.shared().await?;
        change_event_store_login(lab).await?;
    }
    lab.spoiled();
    let refused = |e: &Value| {
        let t = e["error"].as_str().unwrap_or("").to_lowercase();
        ["401", "403", "unauthorized", "unauthorised", "forbidden", "password", "authentication", "28p01", "access token", "api token"].iter().any(|w| t.contains(w))
    };
    let halted = |l: &Vec<Value>| l.len() == 2 && l.iter().all(|e| e["state"] == "halted");
    let list = match lab.until(120, async || Some(lab.subs().await).filter(halted)).await {
        Some(l) => l,
        None => lab.subs().await,
    };
    f.same("subscriptions listed", 2, list.len());
    for e in &list {
        f.want(e["state"] == "halted" && e["attempts"] == 3 && e["event"]["type"] == "read-after" && refused(e), &format!("{} up to 120 s after the login changed", sid(e)), "halted, attempts 3, event type read-after, an error that names the refused login", e);
    }
    tokio::time::sleep(Duration::from_secs(8)).await;
    let later = lab.subs().await;
    f.want(!later.iter().any(|e| e["state"] == "running"), "the subscriptions 8 s later", "none is running again", json!(later));
    f.done()
}

// ---------------------------------------------------------------- the indexes of the read store

fn companies_indexes(lab: &Lab<'_>) -> Result<BTreeMap<String, Vec<String>>> {
    Ok(lab.indexes("rm_companies")?.into_iter().map(|i| (i.0, i.1)).collect())
}

// blueprint-test: R3-4.index-conflict-at-boot-exits-78
pub async fn index_conflict(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let all = companies_indexes(lab)?;
    let Some(name) = all.iter().find(|(_, k)| k.first().is_some_and(|k| k.contains("name"))).or(all.iter().next()).map(|(n, _)| n.clone()) else { bail!("app.rm_companies has no index") };
    f.note(format!("the clash is on the index {name}"));
    for r in ROLES {
        lab.stop(r)?;
    }
    lab.js(&format!("d.rm_companies.dropIndex('{name}'); d.rm_companies.createIndex({{zzz: 1}}, {{name: '{name}'}}); print('{{}}')"))?;
    let case = format!("the index {name} on another key");
    let mut started = Vec::new();
    for role in ROLES {
        started.push(lab.one_off(role, &case, &BTreeMap::new(), &[])?);
    }
    expect_78(lab, &mut f, started, Some(("configuration error", "readStore", "read store"))).await;
    lab.spoiled();
    f.done()
}

// blueprint-test: P1001-2.api-creates-the-indexes-before-it-serves
pub async fn indexes_before_serving(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let want = companies_indexes(lab)?;
    f.want(!want.is_empty(), "setup: the indexes of a running app in app.rm_companies", "some", "none");
    lab.stores_only().await?;
    lab.up(&["api"]).await?;
    let start = Instant::now();
    loop {
        if lab.request("GET", "health", &[], None, Duration::from_secs(2)).await.status > 0 {
            break;
        }
        if start.elapsed() > Duration::from_secs(120) {
            f.want(false, "GET /health of an api without a worker", "an answer within 120 s", "none");
            return f.done();
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    docker(&["kill", &lab.c("api")?])?;
    f.same("indexes of app.rm_companies at the first answer of /health", want, companies_indexes(lab)?);
    f.done()
}
