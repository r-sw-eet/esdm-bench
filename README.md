Part of the ESDM generator family (spec: https://github.com/r-sw-eet/esdm-extensions); Version: v0.3.0

# esdm-bench

Speed benchmark for the ESDM generator family: realistic workloads, one neutral client, every
target end to end.

Six generators (`esdm-2-{nimbus,symfony,python,opencqrs,rust,golang}`) turn one ESDM model into apps that
serve the same HTTP contract (the C4 suite in `esdm-extensions/conformance`). esdm-bench drives
every target's app through that contract with the same deterministic workload and measures boot,
writes, the backlog drain and projection rate, steady-state freshness, final catch-up, reads,
timers and outbound calls. After each run it checks the read
side against the workload's expected end state, so a fast but wrong target cannot win.

## Build

```sh
CARGO_BUILD_JOBS=4 nice -n 19 cargo build --release     # throttled when the box is busy
cargo test --release
```

The binary is `target/release/esdm-bench`; run it from the repo root (or pass `--root`).

## Generate workloads

```sh
./target/release/esdm-bench gen                    # every app, scale 1, seed 1
./target/release/esdm-bench gen --app todo --scale 0.1 --seed 7
```

Files land in `data/workloads/<app>/s<scale>-seed<seed>/` (gitignored): `commands.ndjson` (the
ordered command list), `queries.ndjson` (the read mix), `expect.json` (the expected end state) and
`meta.json` (counts). The same seed gives byte-identical files; `run` and `matrix` generate a
missing workload on the fly.

## Run one target

```sh
./target/release/esdm-bench run --app directory --target python-postgres --scale 0.1
```

Before every Docker build a run needs 20 GB free on `/`; a busy box (THROTTLE) builds niced, one
service at a time, and a stalling one (WAIT) is waited out. The GO gate sits after the build and
before boot, write and read: it runs `~/.claude/skills/resource-check/check.sh` without counting
the bench's own processes or containers, and waits (re-checking every 15 s, printing
`GATE-STALLED` after 15 minutes) until the verdict is GO. With `--allow-noisy` it goes ahead
instead and marks the result noisy. Useful flags:
`--source example` (copy the repo's generated example instead of generating from the canonical
model), `--write-concurrency 16`, `--read-concurrency 16`, `--keep` (leave the stack up),
`--mock-fail-first 0.05` (5% of first outbound calls get a 500), `--label <name>`,
`--port 18280 --mock-port 18281` (other ports than bench.yaml's; the stack dir and compose
project get a `p<port>` prefix, so the run never meets one on the default ports; `--stack-prefix <name>`
names them instead).

The compose files of the app are read as `docker compose up` reads them: `compose.yaml` and, when it is there,
`compose.override.yaml`, which switches the `/_dev` routes on (R10-18) and has the local secrets of the stores
(R11-23). `docker compose config` merges them, so tags like `!reset` mean what they mean to compose. A reference with
a default of its own (`${ESDB_API_TOKEN:-local}`) is filled with that default: no variable of the calling shell
changes a run.

Exit code 0 when every check of the run passed, 1 when one failed, 2 when the stack could not be generated,
built or booted. A run checks the end state (`verify`) and that every command, query and wait went as the
workload expects; each failure is printed as a line `failed: ...`. Until December 2026 `run` and
`matrix` ended with 0 in every case, so a script had to read the result file. `matrix` still runs to its end and
then exits with the worst code of its runs (with `--resume` the kept results count too).

`--stores-in-memory` (`run`, `matrix`, `conform`) keeps the data of the stores in `/dev/shm/esdm-bench/<project>/`, one
folder per named volume, for a machine whose disk is busy. A store that is stopped, restarted or recreated finds its
data again, which a tmpfs volume would lose. The folder goes with the stack, also after Ctrl-C or SIGTERM; after a
SIGKILL the next run of the same stack removes it. The result says `stores_in_memory` and the report warns: these
speeds do not compare with runs on a disk. A large run needs that much memory.

An app never calls a real provider: `<SYSTEM>_BASE_URL` of every outbound system points at the bench's mock, in
`run`, `matrix` and every check of `conform`. When the wiring is missing, or the compose file has such a variable
that the bench does not set, the app is not started.

## Run the matrix

```sh
./target/release/esdm-bench matrix --apps all --targets all --repeats 3
./target/release/esdm-bench matrix --apps todo,search --targets symfony-postgres,python-postgres,opencqrs-esdb --repeats 3 --label nightly
```

`--skip-failed-from <label>` records every app x target that failed in that earlier run set
(the smoke run, say) as FAIL with its reason, without timing it. `--resume` keeps result files
that exist already, so an interrupted matrix continues where it stopped. `--order repeat-major`
runs repeat 1 of every app x target first, then repeat 2, then repeat 3, so a first full picture
comes early (the default `app-major` keeps a pair's repeats together).

`variants:` in `bench.yaml` adds a target that is another target's generator with other
options (merged over the base's `options` and `env`), run and reported as a target of its own:
`python-postgres+granian` is `python-postgres` generated with `server: granian`. `--targets all` includes them.

`known_issues:` in `bench.yaml` lists generator bugs seen in runs (app, target, note). The bench
copies the note into each matching result and shows it in the report; it never works around one.

One stack at a time. Every run writes `data/results/<label>/<app>__<target>__r<n>.json`, the
folder gets a `summary.json`, and the report is rendered after every app. Each result stores the
plan it belongs to as `repeats_planned` (the matrix's `--repeats`, 1 for a single `run`), so the
report can tell an interrupted set from a complete one.

## Read the report

`data/artifacts/artifact-001-bench-report/index.html` (local only, never published;
`esdm-bench report [--results <label>|all]` renders it again). It opens with an overview (targets
by app, write throughput) and the fastest and slowest target per phase. The overview ranks
targets by apps passed first and by score only among targets that passed the same number of
apps; an app counts as passed only when every planned repeat ran and passed verification. A
failed, flaky, unfinished or not run app so never lifts a target, and no penalty weighs speed
against correctness. Each app cell shows the median over the passing repeats and passed/planned
repeats (`3/3`): after an interrupted matrix, 2 of 3 planned repeats show as an amber `2/3` and
do not count as passed, and the page says how many planned repeats have no result. Results
recorded before `repeats_planned` existed carry no plan: the page says so and shows passed/run
for them, and `report --planned-repeats 3` states their plan (it never overrides a stored one).
The score is the geometric mean of each app's write throughput relative to that app's fastest
target that passed it, over the apps the target passed. Read p95 under load is the geometric
mean of each app's median read p95 in the mixed phase over one app set shared by all targets:
the apps with a mixed phase that every ranked target (one that passed at least one app) passed.
An app that any of them failed, did not finish or did not run is left out for every target, so
failing a slow app never improves the value; the page names the set, and the column is empty
when no such app exists (each app's Mixed load table has the values per app).
Per app: a write table and a read table, one row per target with the medians over the repeats
that passed verification, bar charts for write throughput, write p95, read p95, backlog
drain, projection rate and final catch-up, and a details block per run with per-kind latencies, status counts, unexpected
answers, the correctness checks and the machine context. A red verify column means the target
answered but ended in the wrong state; a `noisy` tag means the machine was busy when the run
started, so its numbers are not comparable. A "How to read the numbers" block at the top defines
every metric in one line. Every table opens best first by its main metric (higher is better for
throughput and projection rate, lower for latency, boot, build, drain, freshness, catch-up and
lag), with FAIL
rows at the bottom, a rank column and the best value per column in bold. Click a header to sort
by it (again to reverse), or switch to alphabetical order (German collation, numbers by value);
the choice is kept per table in the browser.

## Teardown

Every teardown (`run`, `matrix`, `conform`, and each contract check's reset) goes through
`stack::down`: `docker compose down -v --remove-orphans`, then it removes the anonymous volumes the
project's containers had mounted. A container that compose recreated (`up --force-recreate`, as
`config-errors` does) inherits its anonymous volumes, and `down -v` leaves those behind. Ctrl-C and
SIGTERM tear down every stack still up before the process exits (code 130); `--keep` keeps it.

## Process shape: api and worker

Since wave 3 (decision D1) every generated compose runs one image in two roles: an `api` service
(`APP_ROLE=api`: commands, queries, `/health`, `/_dev`) and a `worker` service
(`APP_ROLE=worker`: subscriptions, projections, policies, process managers, outbound handlers),
beside the stores. Before, most targets ran everything in one `api` process; python and symfony
already ran extra workers. The bench treats every target the same:

- only `api` is published; the outbound mock's wiring env and `host.docker.internal` go to every
  app service (built here, running a built service's image, or carrying `APP_ROLE`), so the worker
  reaches the mock too;
- `boot` ends when `GET /health/ready` answers 200 (blueprint R9-8); only an app that answers 404 there
  is asked for `/_dev/catalog` as before, and the run prints that. Then `run`, `matrix` and `conform` wait
  until the worker runs its feeds (`docker compose exec -T worker ops status --alive` exits 0,
  the D5 liveness command, polled every 250 ms). Only then do the timed phases start, so the
  drain and freshness numbers never include a worker that was still starting. The wait is stored
  as `worker_alive_s` (null for a stack without a `worker` service or without the repair CLI);
- each result stores `process_shape` (e.g. `api(api) + worker(worker)`), so results before and
  after the split can be told apart. Nothing a phase measures changed; compare drain and
  freshness across the split with care, since projections now run in another process than the
  api.

## What a run measures

| Phase    | Measured                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
|----------|--------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------|
| build    | `docker compose build` of the generated app (s)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| boot     | `up -d` until `GET /health/ready` answers 200 (s)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| write    | commands/s, latency p50/p95/p99/max overall and per command kind, status counts, expected refusals vs unexpected answers, awaits (waits for an asynchronous reaction before a dependent command)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| drain    | after the write phase, before the mixed phase: from the write phase's last answer until the newest write-phase writes show on the read side (s), the backlog (accepted writes not yet visible when the write phase ended) and the projection rate (backlog / drain time, writes/s). Timed on up to 128 marker writes (16 for apps whose probe pages through a list) spread over the phase, each a key's last write there, found through `probes()`. Apps without a mixed phase use the end-state totals instead, and have no projection rate                                                                                                                                                                                                                             |
| mixed    | starts only after the drain; reads and writes at once (default 90/10 of max(200, 3000 x scale) operations, `--mix`, `--mixed-concurrency 16`, `--mixed-ops`): read q/s and p50/p95/p99 under write load, write cmd/s and latency under read load, steady-state freshness (write answer until a read shows it, on a read side that has caught up with the write phase, sampled per write kind through `probes()` in `src/apps/mod.rs`, only on a key's last accepted write of the phase, the others count as `superseded`; users, trials and manufacturing requests page through their unfiltered lists, search through the company's name in its district at the model's cap of 50; misses are listed as `missed`; external-systems has no read side and no mixed phase) |
| catch-up | after the mixed phase (or the write phase when there is none): from the last write's answer until the read side shows the expected end totals (s)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| timers   | trials: from a trial's timer due moment (answer + 3 s) until its move shows in the read model; library: from the due moment of a check-out with a past reminder date (the loan first showing in `list-loans?copyId=`, polled every 50 ms; the hop from the answer to it is reported apart as "due after the answer") until the loan shows as reminded or overdue. Seen at the earlier of the 250 ms list poll and the await of the step gated on that state (the return or renewal), so a row the next step clears before the poll still counts (ms)                                                                                                                                                                                                                     |
| outbound | external-systems: from the listing's answer until the mock receives its welcome mail (ms)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| verify   | the end state: totals, every expected row compared on its fields, sampled lookups, mock deliveries, the event window                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| read     | latency per query kind at fixed concurrency, unexpected statuses                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| machine  | CPU, RAM, swap, load, PSI (`/proc/pressure`), free disk, running containers, resource-check verdict, power source, platform profile and CPU governor, before and after                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |

A capture that can never arrive (its command failed, or its await timed out) is marked lost,
and every command or await that needs it is skipped at once instead of waiting out its own
timeout. A run with lost captures is FAILED ("cascade"), with the first 20 losses and the answer
of the command that named their source (e.g. the check-out whose loan never showed) in the
result. If no command answers and no await resolves for 300 s, the stall guard ends the phase
and the run is FAILED ("stalled") with its counts. A phase that crawls is capped: the write
phase at 20 min and the mixed phase at 10 min at scale 0.25, linear in the scale and never
below 5 min; on the cap the run is FAILED ("too slow: N of M commands answered in T s,
X cmd/s"). The drain and the final catch-up are each capped by `--catchup-timeout-s` (300 s); a
drain that runs out keeps its drain time empty and the mixed phase starts anyway. The partial numbers stay in
the result json for the record. FAILED runs never show as speed numbers.

A run on battery, or one whose power source, platform profile or governor changes, prints a warning,
is marked noisy and keeps the reasons in `power_warnings`.

The time limit of an await (`--resolve-timeout-s`) starts when everything it builds on is there:
the names in its query and the steps in `after`, which another command sets with `mark`. Before
workload format 7 it started with the phase, so on a slow machine a wait ended before the command it
waited for had been answered. A command without an answer within 60 s is neither refused nor failed:
the app may have done it. It counts as `unanswered`, the commands that build on it are not sent and
count as `skipped_behind_unanswered`, and the run does not pass. Every 60 s a phase prints how many
answers and fulfilled waits came and what it waits for (the longest wait by name); the errors
"stalled" and "too slow" end with the same text.

Every capture has exactly one producer in the workload (a command's answer or one await), and
each await that captures matches a row only its own entity can have, whatever the read side's
lag or tie order. Library's policy copy is captured only by `await-first-copy`, which runs on the
title's key before any `add-copy` of that title, so it is the title's only copy then; the first
check-out waits for that captured id (since workload format 4; format 3 also captured it in the
check-out's catalog wait, which could catch an extra copy listed first). Captures are set once:
a later match naming another row is kept out and counted as `capture_clashes`, and the run is
FAILED ("ambiguous await or duplicate rows", with the capture and both row ids of the first
clash). The cause is either an await that fits several rows or a read side that lists a row
twice; the message names neither side.

The mixed phase runs the last writes of the workload (the late lifecycle steps and new
entities, with their waits), so per-key order and the end-state check hold; the write phase
runs everything before them. Its reads are drawn from the app's query mix on the workload seed.
Between the two phases the drain waits until the read side has caught up with the write phase,
so the mixed phase's freshness is steady-state freshness and the write-phase backlog shows on its
own, as drain time and projection rate. The two answer different questions: a target that writes
faster than its projections apply builds a larger backlog (a longer drain) at the same projection
rate. Runs recorded before the drain existed have no `drain` field; their freshness still holds
the backlog, and the report shows their drain as a dash. The projection rate counts accepted
writes, not events: `/_dev/events` serves only the newest slice of the log, so the bench cannot
count events on every target, and one accepted write appends at least one event. A dash means no
marker was missing when the write phase ended (the read side kept up). Final catch-up is measured
from the last write of either phase. The separate read phase still runs afterwards, so the report
can set reads alone against reads under load.

Commands with the same ordering key never overtake each other (one entity, or one e-mail address
for the users boundary); everything else runs at the fixed concurrency. Only the POST itself
holds one of the concurrency slots: a command that waits for its key or for the read side holds
none, so a wait never starves the command it waits for. A `409 CONCURRENCY_CONFLICT` (a lost
optimistic lock) is retried up to 5 times, as a real client would, and counted as
`conflict_retries`; the latency covers all attempts. The stack runs on the
bench's own ports (api 18160, outbound mock 18169; the C4 runners own 1811x to 1815x) and is torn
down with `down -v --rmi local`.

## Workloads (scale 1)

| App              | Entities                                                         | Commands             | Expected refusals | Shape, and why it is realistic                                                                                                                                                                                                                                                                                                       |
|------------------|------------------------------------------------------------------|----------------------|-------------------|--------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------|
| todo             | 3,000 tasks                                                      | 7,118                | 93                | A team's task list over months: a third reworded, 62% completed (6% re-opened), 15% deleted; a stale tab editing a deleted task is refused. A few thousand tasks is what a busy team list holds.                                                                                                                                     |
| orders           | 3,000 orders                                                     | 9,004                | 551               | A small web shop's season: 78% paid in full and mostly shipped, 6% short-paid (the FEEL guard refuses the shipment, the shop cancels), 8% cancelled unpaid, ship-before-pay and double payments refused. Amounts are log-normal around 140 EUR, with cents.                                                                          |
| manufacturing    | 400 requests, 395 quotes                                         | 1,350 (with awaits)  | 206               | A contract manufacturer's RFQs in a year: real products, quantities 1 to 5,000 (about 2% a mistyped 0, which gets no quote: the policy has the constraint `quantity > 0`), tags; the policy drafts a quote, sales prices, sends, accepts or rejects; the send and accept guards refuse what the model refuses (no "c" in the product, expired, too little value). |
| directory        | 20,000 companies                                                 | 20,936               | 33                | The regional B2B directory (Südwestheide, Rohm, OWL): German names with umlauts and legal forms, 33 WZ 2008 branches weighted to metalworking, 15 districts and 100 towns, listed over 2019 to 2026; 5% renamed. 20,000 is about the size of the region's company register.                                                          |
| search           | 20,000 companies                                                 | 20,929               | 26                | The same population with city, branch titles, descriptions and coordinates; reads are word searches with folding, second spellings, prefixes, typos, two words, facets and distance.                                                                                                                                                 |
| users            | 10,221 users                                                     | 11,388               | 373               | 10,000 sign-ups with German names and mailboxes: 3% sign up twice (the e-mail boundary refuses), 8% are removed and 30% of those addresses are taken again. A product with ten thousand accounts.                                                                                                                                    |
| trials           | 1,000 accounts                                                   | 1,333                | 14                | 75% start a paid plan; 40% of those subscribe in time, the rest are moved to the free plan by the process manager's 3 s timer; double subscribes and double downgrades are refused.                                                                                                                                                  |
| external-systems | 1,000 companies, 1,000 payments                                  | 2,047                | 21                | Each listing sends one welcome mail to the outbound mock; each payment settles by a signed webhook; 3% are redelivered (200, no second command), 1% carry a bad signature (401), 1% of listings are double-submitted (409).                                                                                                          |
| library          | 3,000 titles, 4,500 copies, 4,000 readers, 6,000 loans, 313 fees | 39,829 (with awaits) | 937               | A city library with three branches: catalog with policy-stocked first copies, one card per e-mail, renewals (the third refused), reservations, reminder mails, overdue loans whose fee a signed webhook settles. Every step that depends on a reaction waits for the read side first.                                                |

Every value a workload sends is one its model allows: `src/apps/door.rs` holds all commands of all apps to the
command schemas, and itself to the family's `door-value` vectors. A date-time is sent as `2099-03-01T17:00:00Z` and
expected as `2099-03-01T17:00:00.000Z`, the form every app stores (blueprint R10-10, since workload format 6), so
library fails in the check of its loans on a generator without that rule.

manufacturing needs a generator that enforces the constraints of a policy (blueprint R9-4). One that does
not yet drafts a quote for quantity 0, and the run fails in the checks `quotes` and
`no-quote-for-quantity-0`; the second names the rule. A very small run (scale 0.02, seed 1) holds no request with
quantity 0 and cannot show that mistake; use scale 0.3 or more.

`--scale` multiplies every entity count (0.01 gives smoke sizes). The read mix has 3,000 queries
at scale 1 (at least 200).

## Level 2: load conformance (`conform`)

C4 (`esdm-extensions/conformance`) replays one golden scenario per app. Level 2 boots the same
app and checks what a replay cannot see. Every generator must pass both levels; each generator
repo has one entry point, `scripts/conformance-full.sh`, that runs C4 and then this.

```sh
./target/release/esdm-bench conform --target nimbus-postgres                     # directory, library, search, external-systems
./target/release/esdm-bench conform --target python-postgres --app library --checks concurrency
./target/release/esdm-bench conform --target nimbus-esdb --app external-systems --checks duplicate-create,health,restart
```

Exit code 0 when every selected check ran and passed, 1 when one failed, 2 when a stack could not be
built or booted, 3 when nothing failed but a selected check ran on no app, or nothing ran at all. A
catalog ID of a tier that was not asked for, or of the other event store kind, is not selected by a
group: it counts as skipped, with the reason, and gives 3 only when it was named. A check whose ID is no
longer in `blueprint/tests.json` does not run and gives 3, and the other checks run all the same. IDs of
the catalog that have no check here are listed at the end. The last lines count
per check (failed on one app is failed) and per check run. The stack runs on 18170 (mock 18179, `--port`, `--mock-port`), in its own stack dir and
compose project (`conform-<app>-<target>`), so it never meets a bench run. One JSON report per app
goes to `data/results/<label>/conform__<app>__<target>.json` (default label `conform-<time>`).

| Check                                         | How                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     | Catches                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
|-----------------------------------------------|---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------|---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------|
| `concurrent-writers`                          | 16 writers: 192 creates on fresh subjects, then 128 renames on 4 shared subjects (todo, directory, search); library instead races 16 same-e-mail registrations, 16 check-outs of one copy and 16 renewals of one loan, three times each, sends 8 overdue loans to the process manager, then 4 more at once for two readers (two fines block one reader) while 16 place-holds race each new loan against the process manager's commands. Meanwhile `/_dev/events` is polled every 100 ms and the 50-row windows are stitched into the full log (rounds stay under 45 events, so windows always overlap). | an event that shows up behind one already read (committed out of feed order: a feed skips it), an accepted command whose event is missing or doubled, a refused one that left an event, per-subject playheads with a gap (Postgres targets), a race that lets more than the model allows through, a process-manager step or reminder mail that runs twice, a policy or process-manager reaction dropped while its command contends (1002 section 6: each reminder, overdue mark, fine, block and first copy exactly once), a read side that does not converge to what the log implies |
| `search-narrowing`                            | seeds 1,000 to 5,000 rows (at least `--min-rows`, at most `--max-rows`, stopping after `--seed-budget-s` once the minimum is in), probes with rare words first, then 5 selective searches or lookups; counts the rows the store examined on the read model's collection or table: Mongo profiler `docsExamined`, Postgres `pg_stat_user_tables` `seq_tup_read + idx_tup_fetch` (read 11 s after the queries, the stats flush interval). Bound: max(50, rows/50) per query.                                                                                                                              | a search or lookup that reads the whole read model                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `read-model-indexes`                          | lists the store's indexes after the run; every field a query constraint compares on a tabular read model, and every field compared with `=` on a search-index one, must lead an index of that read model's collection or table                                                                                                                                                                                                                                                                                                                                                                          | a missing read-model index                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| `duplicate-create`                            | every create of `/_dev/catalog` that takes a caller-assigned `id` (external-systems: `list-company`, `settle-payment`; the other apps mint every id and SKIP): 8 creates of one fresh id at once, then one more                                                                                                                                                                                                                                                                                                                                                                                         | a create on a taken id that answers 500 or `409 CONCURRENCY_CONFLICT` (1002 section 4), two creates of one id let through; exactly one 2xx, every other answer exactly `409 {"error":"CONFLICT","message":"Subject /<aggregate>/<id> already has events","details":{"errorCode":"SUBJECT_NOT_PRISTINE"}}`                                                                                                                                                                                                                                                                             |
| `lost-race-answer` (`--checks lost-race`)     | contended writes sent all at once without the client retry: 64 renames on 2 subjects, twice (todo, directory, search); library 32 check-outs of 2 copies, 32 renewals of their 2 loans (boundary) and 16 same-e-mail registrations (boundary)                                                                                                                                                                                                                                                                                                                                                           | a lost race answered 500 or with a code outside 1002 section 5; every 409 must be `CONFLICT` with a domain refusal (`ILLEGAL_TRANSITION`, `GUARD_VIOLATION`, `INVARIANT_VIOLATION`), `CONCURRENCY_CONFLICT` "`<command>` lost 3 concurrent writes" or `CONCURRENT_WRITE` "`<command>` lost 16 concurrent writes on `<boundary>`" (fewer only after 20 s, R10-11), and each contended subject takes at least one write                                                                                                                                                                 |
| `subscription-health` (`--checks health`)     | after the checks above: `GET /health` and `GET /health/subscriptions`, re-read for up to 30 s while a subscription is `retrying`                                                                                                                                                                                                                                                                                                                                                                                                                                                                        | a missing health surface, an entry not in the 1002 shape (`id`, `state` running, retrying or halted; a retrying or halted one also `event {id, type}`, `error`, `attempts`, `since`), `status.subscriptions` not `OK`, a non-empty `haltedSubscriptions`, a subscription halted (or still retrying) after a normal run (1002 section 3)                                                                                                                                                                                                                                               |
| `restart-without-replay` (`--checks restart`) | waits until the event window, the outbound mock's calls and every list query (first 50 rows) read the same twice 2 s apart, restarts every built service of the stack (api, workers; never the stores), waits until it is ready, then re-reads every second for 15 s                                                                                                                                                                                                                                                                                                                                    | a policy, process manager or outbound handler without a durable cursor (1002 section 7): any new event or outbound call after the restart, or a read model that differs 15 s after it                                                                                                                                                                                                                                                                                                                                                                                                 |
| `odd-inputs`                                  | every command of `/_dev/catalog` with an empty body, broken JSON, `[]`, `null`, `{}`, an unknown, malformed (`bad$.~:@ü`), empty, slashed, 600-character or numeric id, and each field with wrong types and `null`; every query with wrong parameter types, unknown and doubled parameters; then one valid create must still reach the read side                                                                                                                                                                                                                                                        | a 5xx on odd input, a projection stopped by an odd accepted command                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |

The checks run in the order of the table; `restart` comes before `odd-inputs`, so odd data never
decides whether a restart replays. `duplicate-create` needs an app whose creates take an id, which is
why external-systems is among the default apps. In the default set a check that fits none of the given
apps is skipped with its reason (`--app todo` has no search to narrow); a check named in `--checks`
must run on one of them, or the exit code is 3.

Not checked: a lost race that a process manager's own command is forced to lose. The library model
has one neutral concurrent write per loan (a place-hold), so such a race is likely but not certain;
the exactly-once counts hold either way and catch a dropped reaction whenever it happens. Not
checked either: the write path's round trips (the append under its lock). From outside they only show
as throughput, and a throughput floor on a shared box is flaky, so there is no such check.

### Family contract checks (`--checks contract`)

Black-box tests of the runtime contract (esdm-extensions Generator Proposal 1002, formerly 0017) and the family rules F1
to F9. They exist because fixes for these rules landed in one generator at a time and nothing
checked them on every target. The same scenario runs on every target, through HTTP, Docker and
the stores only, never through a generator's own code. They are opt-in: `--checks contract` runs
all of them, each also runs by name, and the default `--checks` list does not contain them. They
never touch `run` or `matrix`, so nothing the speed bench measures changes.

```sh
./target/release/esdm-bench conform --target rust-postgres --app library --checks contract
./target/release/esdm-bench conform --target python-postgres --app library --checks halt-counting,pm-outbox
./target/release/esdm-bench conform --target nimbus-esdb --app search --checks facets
./target/release/esdm-bench conform --target symfony-postgres --app library --checks contract --stack-prefix ctest --port 18880 --mock-port 18889
```

Every check needs `--app library` (a policy, a process manager, a searched read model), except
`facets` (`--app search`), `feed-transport-cut` (`--app todo`), `readiness` and `health-shape` (any app). Each check starts from a fresh stack
(`down -v`, `up -d`), so one check never decides another; a full run on one target takes 5 to 15
minutes. `--stack-prefix` names the stack dir and compose project (`<prefix>-<app>-<target>`,
default `conform`), so two conform runs of one app and target on different ports never share a
stack. Each result in the JSON report carries the rule it holds in `rule`.

| Check              | Rule                                              | How                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     | Fails when                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
|--------------------|---------------------------------------------------|-----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------|-----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------|
| `exactly-once`     | F1; 1002 sections 2, 7 and 9                      | 960 copies and 40 readers are set up; then 8 rounds: writers send titles (the policy `stock-first-copy` mints each first copy) and overdue check-outs (the policy opens the loan, the process manager reminds, marks overdue and charges the fee, a policy blocks the reader) without a pause, and 0.9 to 2.4 s into the load every built service is killed with `docker kill` and started again. Each kill meets many reactions between their store write and their cursor move. The answer of a command that was in flight at a kill is unknown, so nothing is compared with what was sent: after the last kill the read side's own totals must agree.                                                                                | more first copies than titles, more loans than copies on loan or more fines than overdue loans (a reaction ran twice: F1; the ids that occur twice are named), fewer (a reaction was lost: 1002 section 2), a loan that never turns overdue, a reader with a fee who is not blocked, a halted subscription. Proven on a copy of the nimbus example with the causation guard switched off: 18 doubled first copies, 9 doubled loans, 17 doubled fines                                                                                                                                                                                                                                                                                                                                                                                                      |
| `halt-counting`    | F2; 1002 sections 1, 2 and 12; 1001 M16           | A store-side constraint refuses one reader's row in the `readers` read model and takes seconds to do so. After the first and after the second real refusal the read store is killed for 8 s (the next attempt meets a dead store: a transient failure). The store's own log counts the real refusals, by the time the store wrote and with a wait for late lines. Then the constraint is removed and the app restarted; the halt must stay (1002 section 12), and `ops retry <subscription>` in the worker resumes it.                                                                                                                                                                                                                                                                              | the subscription halts before the third real failure (a transient failure counted), still retries after it or is tried a fourth time (a transient failure reset the count), `attempts` is not 3, a restart alone that resumes the subscription or clears its halt, or the row missing 15 s after `ops retry`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| `halt-health`      | 1002 sections 2, 3 and 12; F3; 1001 M16           | A constraint refuses one title's row in the `titles` read model, so exactly one subscription cannot handle one event. After the halt, 12 more titles and 12 readers are written, one per second, and `/health` is read each time; then one probe runs through every other subscription (see `store-restart`). Then the constraint is removed and the app restarted; the halt must stay (1002 section 12), and `ops retry <subscription>` in the worker resumes it.                                                                                                                                                                                                                                                                      | no halt within 90 s, `/health` not 200 with `status.subscriptions` `HALTED` and the entry in `haltedSubscriptions` on every read, an entry not in the 1002 shape, `attempts` not 3, the wrong event type, more than the one subscription listed as halted, `/health` and `/health/subscriptions` naming different ones, any other subscription stopped (the policy on the same event type: a title without its first copy; the probe: loan, overdue, fee, mail, block, unblock; a reader missing), a restart alone that resumes the subscription or clears its halt, or a title missing 15 s after `ops retry`. Proven on copies of the nimbus example: /health always OK, a cursor that moves past the halted event, a halt after 5 attempts each FAIL                                                                                                   |
| `reaction-refusal` | D12; 1002 sections 6 and 8; F3                    | Three fees for reader ids the `block-on-fee` policy cannot block (unknown, malformed `bad$.~:@ü`, 600 characters), then a fee for a real reader                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         | a subscription halts on the refused command, or the policy stops without a halt and the real reader is never blocked; any subscription showing `retrying` (or halted) in the 10 s after the odd fees, polled every 250 ms: a domain refusal is final after one send (D12)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| `pm-outbox`        | F4; 0006 section 8                                | A constraint on the event store refuses the `fine-charged` event of one loan, so the process manager's `charge-fine` fails for a reason that is neither a lost race nor a refusal. As soon as the loan is overdue it is returned, which queues `shelve-copy` behind the failing command.                                                                                                                                                                                                                                                                                                                                                                                                                                                | the copy is shelved (a later command overtook the failing one), neither `/health` nor `/health/subscriptions` names the instance within 120 s, the store counted other than 3 refusals (Postgres only), or another loan no longer runs its chain; on PostgreSQL more or fewer than exactly 3 refused appends (D12: a refusal of the command itself is sent exactly 3 times), on both stores a `haltedProcesses` entry without attempts 3 and `command {id, type: charge-fine}`                                                                                                                                                                                                                                                                                                                                                                            |
| `self-restart`     | F5                                                | `docker inspect` of every service's restart policy; then the main process of each service, stores included, is killed with SIGKILL from a helper container in the host's pid namespace (a `docker kill` counts as stopped by hand, so the restart policy would not apply). After each: the probe of `store-restart`.                                                                                                                                                                                                                                                                                                                                                                                                                    | a service without `unless-stopped` or `always`, one that is not running again within 60 s, or a probe step that no longer arrives (the silent subscription and what `/health` says meanwhile are named)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `store-restart`    | F6; 1002 section 7                                | `docker restart` of each store container in turn while the app keeps running, after two identical snapshots of the event window, the outbound calls and every list query. After each restart one probe goes through every subscription of the app: a new title (titles projection, the policy that stocks its first copy, the catalog), an overdue loan (loan policy, process manager, loans and fines projections, the reminder mail, the policy that blocks the reader) and its payment (the policy that lifts the block).                                                                                                                                                                                                            | the snapshot differs after the restart (events lost or written again), a probe step does not arrive within 90 s (a feed that ended with the store, or a cursor ahead of the store; the report names the silent subscription and quotes `/health`, which must not read OK meanwhile), or `/health` lists a halt after the restarts. Proven on a copy of the nimbus example with the store on a temporary directory: 11 events before, 0 after                                                                                                                                                                                                                                                                                                                                                                                                              |
| `search-recheck`   | F8                                                | 40 copies flip between available and on-loan (8 writers) while 8 readers search `q=<word>&status=...` for 20 s                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          | a returned row whose status is not the filtered one. A FAIL is conclusive. A PASS only says that no such row was seen: the window is a few milliseconds per search. Proven on a copy of the nimbus example without the re-check: rows of the other status returned                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| `facets`           | F7; 0009 E4                                       | `--app search`: a company whose `branchCodes` hold a string, a number, a boolean, `null` and an object; the facets of the plain list (the store's query) and of a word search (the runtime)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             | a facet value that is not the string, or a count other than 2. SKIP when the command refuses a non-string item, since no such value can then reach a facet through HTTP. Proven on a copy of the nimbus search example that counts every value: both paths FAIL                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| `readiness`        | family readiness rule                             | `/health/ready` on a fresh connection every 20 ms during a cold boot and during a restart of the app's services; after the first 200, 15 bursts of 24 requests on fresh connections over 3 s: `/health/ready`, a list query, `/health` and the catalog's first create with plausible fields                                                                                                                                                                                                                                                                                                                                                                                                                                             | an answer other than 503 (or no answer) before the first 200, or a request that fails (5xx or no answer) after it: ready was reported before every server process listened, or before a command could be served. "No answer" before the first 200 is allowed on every target: until the server binds its port Docker resets the connection, so no target can answer 503 there (all 10 answered nothing 148 to 787 times on a cold boot). Proven on a copy of the nimbus example whose HTTP isolates listen 4 s before they reach the event store: PASS before the create was added to the bursts, FAIL with it                                                                                                                                                                                                                                            |
| `health-shape`     | D10; 1002 section 3; 1001 sections 2 (M16) and 4  | any app, fresh stack: `/health` and `/health/subscriptions` once every subscription is registered (up to 60 s)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          | `/health` without `status.subscriptions`, `status.processes`, `haltedSubscriptions`, `haltedProcesses`, `degraded`, or an entry in another shape; a status other than OK or a non-empty list on a fresh stack; no `status.httpApi`, `eventStore`, `readStore` (1001 M16); subscription ids other than the model's `<read_model>_1`, `policy_<p>_1`, `pm_<m>_1`, `handler_<h>_1` (1001 section 4). On the library app it then forces a real halt of the titles projection (a store-side constraint) and of one loan-watch instance (the `pm-outbox` constraint) and validates every field of both entries in `/health`, `/health/subscriptions` and `ops status`: `state` `halted`, `event {id, type}` (non-empty strings), `error`, `attempts` a number, `since` ISO 8601; `command {id, type}` or `null` with `event {id, type}`; both statuses `HALTED` |
| `role-split`       | D1; 1001 M16                                      | the services `api` and `worker`, their image ids and `APP_ROLE`, the generated compose's worker ports, the worker's healthcheck; a probe; then the worker is killed (`docker kill`): five reads of the catalog, `/health` and `/health/subscriptions`, a new reader written and 10 s waited; the worker started again; then the api killed                                                                                                                                                                                                                                                                                                                                                                                              | no `api` or `worker` service, two images, a role other than `api`/`worker`, a published worker port, a healthcheck other than `ops status --alive`; with the worker dead: the api not answering, `/health` not in the D10 shape, `/health/subscriptions` listing other ids than before (statuses must come from the store), the new reader projected anyway (the api runs subscriptions); the reader missing 90 s after the worker came back; the worker stopped or restarted by the api's death                                                                                                                                                                                                                                                                                                                                                          |
| `feed-outage`      | D3; 1002 sections 1 and 10                        | a probe; `docker stop` of the event store for 40 s while `/health` and `/health/subscriptions` are read every 500 ms; the store started again                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           | a subscription that never shows `retrying` with `event {id: <cursor>, type: "read-after"}`, any halt, `/health` not 200 or reading HALTED, DEGRADED or a `degraded` entry within the 40 s; a subscription not `running` 90 s after the store is back, a probe step that does not arrive, a role that exited meanwhile (the feed never ends on its own)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `config-errors`    | D4; D3; 1002 section 11; 1001 M16                 | the roles stopped, one configuration broken, the roles started (`docker start`, so no `depends_on` waits); exit codes from `docker events`, recorded from the start (Docker keeps only its last 256 events). At boot: each store stopped (its name no longer resolves), each store host in the app's environment replaced by `w3-no-such-store` (a name that never existed: inside a compose network the lookup fails with EAI_AGAIN, not ENOTFOUND), the event store's credential changed (PostgreSQL `ALTER USER ... PASSWORD`, EventSourcingDB recreated with another `--api-token`), the PostgreSQL database renamed (3D000). After boot: the credential changed while the app runs (PostgreSQL also ends the app's sessions). Last, PostgreSQL only: every table renamed and the read store emptied | at boot: a role that runs 60 s without exiting, exits 0, or an api that answers 200; after boot: a subscription not `halted` with attempts 3 within 120 s (a configuration error is never transient); tables missing: a role that neither exits non-zero nor works like a fresh install (a new reader in list-readers); a boot refusal must exit 78 (1002 section 11)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| `halt-event`       | 1002 sections 2, 3 and 9; 1001 M16                | a slow store-side constraint refuses title A (its title holds the token) and title B (its authors hold it); A goes in first and its first `retrying` or `halted` entry gives A's event id; then B; the bench waits up to 20 s for the store to refuse B (a target with parallel lanes tries it, a serial one never does), narrows the constraint to A only and waits for B in list-titles; for 15 s the entry and `/health` are read every second; then a third title C, refused like A, gets its 3 attempts                                                                                                                                                                                                                            | the entry reading `running`, or naming another event than A, once B stopped failing; `/health` not HALTED with A; with A and C both halted, `/health` or `ops status` naming another event than A, the oldest (an `ops skip` would pass over the wrong one)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| `cursor-replay`    | 1002 section 7; 1001 M7                           | 150 titles written and projected, 5 quiet seconds (the cursor is saved at most every 100 ms), a counter of write statements on the titles relations (MongoDB `$collStats` latency stats; on PostgreSQL a statement trigger, so a no-op replay counts), then `docker kill -s KILL` of the worker (the api without one), start, ready, 15 s                                                                                                                                                                                                                                                                                                                                                                                               | more than 15 write statements on the titles relations after the kill with no new event: the stored cursor did not move while the subscription ran (saved only on stop, or never); a new title not projected after the restart                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| `crash-count`      | 1002 section 12                                   | a slow store-side constraint refuses one title; twice, once `/health/subscriptions` shows the count of a real refusal, the worker is killed with SIGKILL. Before the next one starts, the store ends what the dead one had sent, and the stored count is read. At the end each refusal goes to its worker by the time the store wrote into its log                                                                                                                                                                                                                                                                                                                                                                                      | the count not shown within 60 s, a stored count below what the worker showed or met, or above the refusals it lived to see, no halt within 120 s of the second crash, attempts other than 3, stored count and refusals of the last worker not 3 together. A try refused after the death of its worker counts for nobody                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `halt-durable`     | D5; 1002 sections 2, 12 and 13; 1001 M16          | a slow store-side constraint halts the titles projection; `ops status` and `ops status --alive`; `docker restart` of api and worker; the store's log shows for 20 s more whether a refusal came after the halt, by the time the store wrote; the fix and `ops retry <id>`; a second poisoned title and a normal one, then `ops skip <id> <eventId>`                                                                                                                                                                                                                                                                                                                                                                                                                                          | `ops status` not exit 1 with a halt (0 without), not printing the `/health` shape (D10) or not naming the halt; `--alive` not 0 with a halt; the halt gone from `/health` after the restart or tried again (more refusals); `ops retry` / `skip` not exit 0 with a JSON object; the halted title missing 90 s after the retry, the later title missing after the skip, the skipped one applied, a halt still listed; every `ops` answer in the 1001 M16 JSON shape (`--alive` `{alive, beat}`, `retry` `{retried, event}`, `skip` `{skipped, event}`), the refusals `UNKNOWN_SUBSCRIPTION` (exit 2), `WRONG_EVENT` and `NOT_HALTED` (exit 1) and exit 64 on wrong arguments; the title back within 30 s of `retry` or `skip` (the worker resumes within 10 s)                                                                                             |
| `pm-repair`        | D5; D10; F4; 1002 sections 3, 12 and 13; 1001 M16 | the event-store constraint of `pm-outbox` halts one loan's instance with its return waiting in the inbox; `ops status`; `docker restart` of api and worker; then `ops retry-instance <pm> <instance>`: on PostgreSQL after lifting the constraint, on EventSourcingDB (a schema cannot be removed) with it still in place; a second loan, then `ops skip-instance <pm> <instance> <command>` with the entry's `command`                                                                                                                                                                                                                                                                                                                 | no `haltedProcesses` entry in the D10 shape (`id` `pm_<m>_1`, `instance`, `command`, `error`, `attempts` 3, `since`) or `status.processes` not HALTED; the halt gone after the restart, the copy shelved meanwhile, more than 3 strikes (PostgreSQL); after retry-instance: no fine or no shelving within 120 s, or the shelving before the fine (PostgreSQL), no new halt (`since` unchanged) or a shelving (EventSourcingDB); after skip-instance: no shelving within 90 s, the instance still listed; a `haltedProcesses` entry without `command {id, type}` (or `null` with `event {id, type}`); `retry-instance` / `skip-instance` JSON other than 1001 M16 (`inbox` a number); `skip-instance` gets the entry's `command.id`, or its `event.id` when `command` is null                                                                              |
| `foreign-events`   | D7; 1002 section 15                               | EventSourcingDB only: through the store's API, an event of a type no handler takes (on a fresh subject beside a title), then a probe; then a `title-cataloged` event whose every field has another JSON type than a real one (string to number, number to string, ...)                                                                                                                                                                                                                                                                                                                                                                                                                                                                  | the unhandled event halts a subscription or stops one (a probe step missing); the malformed event halts nothing within 120 s, a halt names another event or attempts other than 3, a row is stored for it or the policy acts on it. A store that refuses the malformed event (a registered schema) holds the rule itself and is noted, not failed. SKIP on PostgreSQL (see below)                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |

Blueprint round 6 (`blueprint/BLUEPRINT.md` in esdm-extensions, rows R6-1 to R6-7). The code is in
`src/conform/contract/family/round6.rs`; each function carries its catalog ID in a `blueprint-test:` line.

| Check | Blueprint test ID | How | Fails when |
|---|---|---|---|
| `pm-timer-without-position` | `R6-2f.timer-fires-on-record-without-position` | a loan due in 2099; its instance in `app.pm_loan_watch` is replaced by a document without `position` whose `remind` timer is due | `remind-borrower` does not take effect exactly once (30 s bound, 8 s more for a second one), the timer stays in the document, the command stays in the outbox, the instance halts |
| `pm-send-halts-instance-only` | `R6-6.send-throw-counts-on-instance` | two planted instances: one owes `charge-fine` with the amount `"zwei"` (INVALID_INPUT, which the error table counts), one a valid `remind-borrower`; then a real overdue loan | the bad instance is not halted with attempts 3 and its command named in `/health` and `ops status`, `pm_loan_watch_1` leaves `running`, the good command is not applied exactly once, the next loan does not run its chain |
| `feed-transport-cut` | `R6-7.feed-transport-failure-is-transient` | `--app todo`: the worker reaches the event store through a TCP relay inside the bench (`fault_proxy.rs`). Three phases cut every feed call for 12 s or longer, at least 4 times each: in the middle of the body, on the request, after one body byte. Every second cut is a reset. Writes go on through the api | a subscription halts, a failure is counted at any time (stored `failures`, or `attempts` above 0 on a `retrying` entry), a subscription is not back to `running` with attempts 0, the worker exits, the rows differ from the writes |
| `pm-concurrent-steps` | `R6-1.stale-step-keeps-queued-command` | two `worker` replicas whose requests to the read store go through a relay that holds one in seven for 250 ms, so a step read by one worker is written after the other moved on; 120 overdue loans in 10 waves; each new loan meets 3 place-holds while its timers fire, then all are returned | a loan without exactly one reminder, overdue mark, fee, block and hold (or shelving), an instance left halted or with a command in its outbox, a worker that stops |

On PostgreSQL the relay cannot tell the feed query from others, so it cuts every query the worker sends
after the login. The todo worker only reads the event store.

The store-side constraints are what makes one handler fail for real without touching a
generator: on a Mongo read model a collection validator, on a Postgres read model a row trigger
(found by the read model's name, as the narrowing check finds it), on a Postgres event store a
trigger on every table that matches the event type and the token, on EventSourcingDB a registered
event schema that forbids the token. The Postgres triggers raise a data exception (`22P05`),
which is neither a lost race nor a taken identity nor an unreachable store. EventSourcingDB
answers an append that breaks a schema with HTTP 409 `schema conflict: ...`, the same status as a
failed precondition (`state conflict: ...`), so an app that tells a lost race by the status alone
retries such a command for ever: `pm-outbox` fails there, and that is what it is for.

What these checks cannot test from outside, and why:

- **A throw while decoding an event or finding its lane key (F3).** It needs a stored event the
  handler cannot decode, and the write side refuses such a payload. Appending one behind the app's
  back needs each generator's event envelope and table layout. `reaction-refusal` covers the part
  that can be reached: an id the target refuses.
- **The number of strikes on EventSourcingDB (F4).** The store keeps no log of refused appends, so
  `pm-outbox` counts the 3 strikes on Postgres only; the halt, its place in `/health` and the
  order are checked on both.
- **The exact kill point (F1).** A kill cannot be placed between two statements from outside.
  `exactly-once` kills under load instead, so that each kill meets many reactions in flight: a
  pass says that 8 such kills produced no double and no loss. Kills timed on single observed
  events (the first version of the check) passed on an app whose replay guard was switched off,
  because the reaction had long moved its cursor when the kill arrived.
- **The search page re-check (F8), reliably.** The race is inside one request. `search-recheck`
  can prove the bug, never its absence.
- **Facets where the command validates array items (F7).** Then the rule holds at the door and the
  check is skipped.
- **A stored attempt count seeded at 2.** Seeding a count needs each target's status store layout.
  `crash-count` reaches the same bug from outside: it kills the worker after each real failure, so
  a count kept in memory, or forgiven when the lane key step passes, never halts.
- **Which row a MongoDB refusal was for, when a driver sends inserts as a document sequence.**
  mongod's slow-query COMMAND line then holds no document; an update's document shows in its
  WRITE line (errCode 121), which the count reads. `crash-count` and `halt-durable` have one
  poisoned row and count every refused write on the collection; only `halt-event` needs the row
  (whether B failed), and there it only decides the wait.
- **The number of sends of a domain refusal (D12).** A refused command writes nothing, so no store
  sees it; `reaction-refusal` catches a retried domain refusal by the `retrying` state it shows.
  The 3 sends of a refusal of the command itself are counted by the store on PostgreSQL only.
- **An outbound call that fails after the cursor moved (at-most-once by moving the cursor first).**
  The bench's mailer has no way to fail a call on purpose yet; `probe` only sees the mail arrive.
- **An event behind the app's back on PostgreSQL (D7).** The event table's layout (columns,
  payload encoding, per-subject playheads, the causation column) is each generator's own; only the
  app writes it. `foreign-events` runs on EventSourcingDB targets, where the store's own API
  writes an event, and SKIPs on PostgreSQL.
- **DEGRADED after 5 minutes (D3).** The limit is not configurable the same way on every target,
  so a shortened outage cannot reach it; `feed-outage` checks `retrying read-after` instead and
  that nothing reads DEGRADED or HALTED within 40 s.
- **The `ops` output beyond `status`.** No document fixes the JSON of `retry`, `skip`,
  `retry-instance` and `skip-instance`; the checks require a JSON object and exit 0, and print
  its key shape in the report so the targets can be compared. `ops status` must print the
  `/health` shape (D10), the one shape the decisions name.
- **The healthcheck cadence (F9).** It is a line in the compose file, not runtime behaviour;
  comparing compose files is a generator test, not a black-box one.

### The family test catalog (`--checks catalog`)

Every black-box ID of `blueprint/tests.json` in esdm-extensions has one check here, so the same code
tests all ten generated apps from outside. The entry in the catalog says what is given, done and
expected; a check tests that and nothing more, and reports what it expected and what it saw.

```sh
./target/release/esdm-bench conform --target python-postgres --checks catalog                      # every core ID on the apps it needs
./target/release/esdm-bench conform --target python-postgres --checks P1002-2.third-failure-halts  # one ID; its app follows from the ID
./target/release/esdm-bench conform --target python-postgres --checks catalog --proposal 0007,0008
./target/release/esdm-bench conform --target python-postgres --checks catalog --tier core,full     # also the long races of tier full
python3 ../esdm-extensions/conformance/blueprint_tests.py check . --level blackbox        # every ID has a marker
```

- `--checks contract` runs these IDs too, beside the older checks above. `--app` narrows the apps;
  `feel` and `courses` exist for `conform` only.
- The checks of one app share one running stack. A check that spoils it says so, and the next check
  gets a new one, so the destructive checks are last in `CHECKS` (`catalog.rs`). Order matters for
  the time of a run, not for a result.
- Failures are provoked through the stores: planted events and records, a validator on a MongoDB
  collection that refuses one row (the profiler counts the refusals), a stopped store, or a
  container that has the store's name and refuses connections.
- A check waits for a state, as a rule up to 60 s, and goes on as soon as it is there: ten targets run on a busy
  machine. A fixed wait is left where the check says that nothing more happens. Where the time is the rule (a timer
  after 3 to 4 s, `/health` within 3 s) the check asks again up to three times and one good answer is enough; the
  earliest allowed time holds for each.
- A container of the app gets 30 s between SIGTERM and SIGKILL: a role may take 8 s and then closes its stores.
- `R11-23.compose-needs-its-secret` starts the event store of the generated `compose.yaml` in a compose project of its
  own (`<project>-secret`), without the rewriting the other stacks get, and removes it. It publishes no port.
- `R11-1.restored-event-store-fires-no-timer` sets the event store back to its first event under the running worker:
  PostgreSQL by deleting the later rows, EventSourcingDB by putting back a copy of its data directory (a helper
  container with the volumes of the store makes both copies). The trial is gone then, so the check also reads the
  record of the process manager: a timer that fired is no longer armed.
- `R11-5.blocked-table-stays-within-the-bound` locks the event table for 100 s under 120 callers and counts the
  sessions of api and worker by their address.
- `R11-27` relies on the collection `derived_fields`, which only the catalog entry names.
- `R10-16.unknown-path-has-the-envelope` asks a second api container without `DEV_CONSOLE`, so a generator has to
  have the switch (R9-7) before it can pass.
- An ID with one kind of event store is skipped on the other. There is no other branch by target.
- The column names of the PostgreSQL event table are a generator's own (`aggregate` and `aggregate_id`
  or `subject`, `event` or `type`, `payload` or `data`). `Columns` in `lab.rs` finds them; a table it
  does not know, or a refused read, is an error of the harness and never "no events".
- `P1001-5.golden-answers-match` replays the scenarios of `esdm-extensions/conformance` against the
  running stack with a runner of its own (`golden.rs`), tested with the `runner-*` vectors.

| Module in `src/conform/contract/family/catalog/` | IDs |
|---|---|
| `shape.rs` | compose file, names, wire format (1001, section 4) |
| `boundary.rs` | dynamic consistency boundaries (0007, R10-11, R10-15) |
| `process.rs` | process managers and policies (0006, section 7, R3-12, R7-10) |
| `query.rs` | list queries (0008, R10-23) |
| `console.rs` | `/_dev` routes and unknown paths (0001, 1003, R7-18, R10-16) |
| `external.rs` | external systems (0010, 1002 section 16, R7-11, R10-5, R10-8, R11-7, R11-12) |
| `runtime.rs` | failure rule, health, outages, a column of a newer release (1002, R10-22) |
| `repair.rs` | halts, `ops`, the hash chain (1002 sections 2, 12, 13, 15, R7-14) |
| `config.rs` | configuration errors and the boot (1002 section 11, R3-4) |
| `golden.rs` | the golden answers (1001 section 5) |
| `operations.rs` | an app in production: body limit, bad bytes, stops, the secret of the compose file, lost stores, silent connections, two workers (R11) |
| `raw.rs` | one HTTP exchange written by hand, for requests no client library sends |
| `lab.rs` | the shared stack, the stores behind it, one-off containers |

## Adding an app or a target

- A new app: a model in the workspace, an entry under `apps:` in `bench.yaml` (with `wiring:`
  when it uses 0010), and a workload module in `src/apps/`, registered in `src/apps/mod.rs`.
- A new target: an entry under `targets:` in `bench.yaml` with the generator command. The
  generator runs in a fresh app dir under `data/stacks/`, so nothing is written into the
  generator repos. Its arguments and `env:` values may use `{home}`, `{repo}`, `{appdir}` and
  `{generator}` (opencqrs pins JDK 21 this way).

## License

[MIT](LICENSE) © 2026 Ralf Süss
