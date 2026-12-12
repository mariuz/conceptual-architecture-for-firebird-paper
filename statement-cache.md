# The Compiled Statement Cache — what makes two statements the same

*A companion to [Conceptual Architecture of Firebird](README.md). Grounded in the vendored [`extern/firebird`](extern/firebird) source (Firebird 6, `master`) and verified against a live Firebird 6 server.*

---

## Table of contents

* [Why the statement cache deserves its own document](#why-the-statement-cache-deserves-its-own-document)
* [The key: what makes two statements the same](#the-key-what-makes-two-statements-the-same)
* [The second key: sharing across users without sharing privileges](#the-second-key-sharing-across-users-without-sharing-privileges)
* [Active, inactive, evicted](#active-inactive-evicted)
* [What a cached plan may not contain](#what-a-cached-plan-may-not-contain)
* [Invalidation is a sledgehammer](#invalidation-is-a-sledgehammer)
* [What MON$COMPILED_STATEMENTS is not](#what-moncompiled_statements-is-not)
* [Live demonstrations](#live-demonstrations)
* [Comparison: PostgreSQL, MySQL, SQLite](#comparison-postgresql-mysql-sqlite)
* [Further reading](#further-reading)

---

## Why the statement cache deserves its own document

Firebird 5 added a cache of compiled statements, and in this collection it is a single bullet in [the main paper](README.md#firebird-5-2024-parallel-execution-inside-the-engine). It is the last of the Firebird 5 features to go unexplained, and it earns a document for a reason that is easy to miss from the feature's name.

Caching compiled statements is not interesting. Every database does it. What is interesting is the question a statement cache is forced to answer precisely: **when are two SQL statements the same statement?** Get that wrong in the permissive direction and you hand one user a plan compiled for another user's privileges, or a plan compiled against a different table than the one the text now names. Get it wrong in the restrictive direction and the cache never hits.

Firebird's answer is unusually legible, because it builds the cache key by hand, byte by byte, in one function you can read in a minute. And the answer turns out to depend on something this collection documented three documents ago: the [schema search path](schemas-and-name-resolution.md). Two identical strings of SQL, prepared by the same user on the same connection, can be two different statements — and the cache knows it.

---

## The key: what makes two statements the same

[`DsqlStatementCache::buildStatementKey()`](extern/firebird/src/dsql/DsqlStatementCache.cpp#L256) packs the identity of a statement into a single byte string:

```cpp
key->resize(1 + sizeof(charSetId) + text.length() + 1 + searchPathLen + 1);

char* p = key->begin();
*p++ = (clientDialect << 2) | (int(isInternalRequest) << 1) | debugOptions;
memcpy(p, &charSetId, sizeof(charSetId));
p += sizeof(charSetId);
memcpy(p, text.c_str(), text.length() + 1);
p += text.length() + 1;

for (const auto& pathItem : *attachment->att_schema_search_path)
{
    memcpy(p, pathItem.c_str(), pathItem.length() + 1);
    p += pathItem.length() + 1;
}
```

Four components, in order:

1. **A flags byte** — the client [SQL dialect](sql-dialect-and-types.md), whether this is an internal engine request, and a debug option (`keepBlr`).
2. **The character set id** — because the same bytes of text mean different things under different [character sets](internationalization.md), and `CS_METADATA` is forced for internal requests.
3. **The statement text**, verbatim and null-terminated. No normalization: whitespace, case and comments all count. `SELECT 1` and `select 1` are different statements.
4. **Every entry of the schema search path**, null-terminated.

The fourth is the one worth stopping on. [The schemas document](schemas-and-name-resolution.md#two-resolution-regimes) established that an unqualified name in interactive SQL resolves through `att_schema_search_path`, so `SELECT ORIGIN FROM CUSTOMERS` means `APP.CUSTOMERS` under one path and `PUBLIC.CUSTOMERS` under another. A cache keyed only on text would happily return the first compilation to the second caller and silently query the wrong table.

Including the whole path in the key is the blunt, obviously-correct fix: change the path and every cached statement becomes unreachable, because the key changed. It costs cache entries — a session that flips its search path repeatedly gets a distinct cached entry per path per statement — but the failure mode of the alternative is silent wrong answers, which is not a trade worth making.

Note also what is *not* in the key: the user. That is the subject of the next section.

---

## The second key: sharing across users without sharing privileges

A compiled statement embeds decisions that depend on privileges. If the cache is shared across users — and it is, being per-database rather than per-user — then a hit by user B on an entry compiled for user A must not skip B's access checks.

Firebird handles this with a **second, separate key**, built by [`buildVerifyKey()`](extern/firebird/src/dsql/DsqlStatementCache.cpp#L294) from the caller's granted roles:

```cpp
const auto& roles = attachment->att_user->getGrantedRoles(tdbb);

string roleStr;

for (const auto& role : roles)
{
    roleStr.printf("%d,%s,", int(role.length()), role.c_str());
    key += roleStr;
}
```

and each cache entry carries a `verifyCache` — a sorted set of role-sets that have already been checked against this statement. The lookup in [`getStatement()`](extern/firebird/src/dsql/DsqlStatementCache.cpp#L72) uses both:

```cpp
if (const auto entryPtr = map.get(key))
{
    const auto entry = *entryPtr;
    auto dsqlStatement(entry->dsqlStatement);

    string verifyKey;
    buildVerifyKey(tdbb, verifyKey, isInternalRequest);

    FB_SIZE_T verifyPos;
    if (!entry->verifyCache.find(verifyKey, verifyPos))
    {
        dsqlStatement->getStatement()->verifyAccess(tdbb);
        entry->verifyCache.insert(verifyPos, verifyKey);
    }
```

The identity key finds the compiled statement; the verify key decides whether the access check can be skipped. A role-set seen before is trusted; a new one pays for a full `verifyAccess()` and is then memoized.

This is a genuinely careful piece of design. The expensive part of a prepare — parsing, name resolution, optimization — is shared across every user of the statement. The security-relevant part is re-run once per *distinct set of granted roles*, not once per user and not once per prepare. Two users with identical role sets share both the plan and the verification; a user with a different role set shares the plan and pays for their own check exactly once.

---

## Active, inactive, evicted

Entries live on two lists, and the distinction governs both eviction and accounting:

- **Active** — the statement is currently held by someone. It is in the cache but not evictable.
- **Inactive** — nobody holds it; it is retained purely in the hope of a future hit.

Only inactive entries count toward `cacheSize`; activating an entry subtracts its size, and releasing it adds the size back. Eviction, in [`shrink()`](extern/firebird/src/dsql/DsqlStatementCache.cpp#L314), therefore only ever touches statements nobody is using:

```cpp
while (cacheSize > maxCacheSize && !inactiveStatementList.isEmpty())
{
    const auto& front = inactiveStatementList.front();
    front.dsqlStatement->resetCacheKey();
    map.remove(front.key);
    cacheSize -= front.size;
    inactiveStatementList.erase(inactiveStatementList.begin());
}
```

Taking from the front while hits splice entries to the back makes this a straightforward LRU over unused statements. The budget comes from [`MaxStatementCacheSize`](extern/firebird/src/common/config/config.h#L299):

```cpp
{TYPE_INTEGER,  "MaxStatementCacheSize",    false,  2 * 1048576},   // bytes
```

**2 MB by default**, measured in bytes of cached statement rather than a statement count. The `false` in the third column is `is_global`, so unlike `ParallelWorkers` this one can be set per database in `databases.conf`. Setting it to zero disables the cache outright, since [`isActive()`](extern/firebird/src/dsql/DsqlStatementCache.h#L93) is just `maxCacheSize > 0`.

---

## What a cached plan may not contain

The key is `(text, dialect, charset, search path)` and the invalidation is
"any DDL, everything". Put those two together and the cache is making one
promise: **everything the compiled statement holds must be derivable from
the schema and the text.** Anything else in there is a value frozen at the
moment of first preparation, and nothing will ever un-freeze it, because
data changes do not touch the cache.

The engine keeps that promise by construction. A compiled statement is
BLR — a *program*. A subquery inside it is a nested `blr_rse` (see [the
optimizer chapter](query-optimizer-and-execution.md#a-subquery-is-a-value-and-it-is-a-subtree)),
opened and fetched on each invocation; an aggregate is an
`AggregatedStream` that counts when it is pulled; `CURRENT_TIMESTAMP` is
an opcode, not a timestamp. Nothing that varies with the data is ever
*computed* at prepare, so nothing that varies with the data can be
cached by accident.

The engine does memoise a subquery that references no outer stream —
`SubQueryNode::execute` checks `FLAG_INVARIANT` and returns the value it
already computed — but look at *where* that value lives. It is in the
**request's impure area**, and `EXE_start` walks
[`statement->invariants`](extern/firebird/src/jrd/exe.cpp#L1027) and
clears every one of them at the start of each execution:

```cpp
// Set all invariants to not computed.
for (ptr = statement->invariants.begin(), end = statement->invariants.end(); ptr < end; ++ptr)
{
    impure_value* impure = request->getImpure<impure_value>(**ptr);
    impure->vlu_flags = 0;
}
```

The split is the whole lesson: the *statement* is shared and cached and
holds only the program; the *request* is per execution and holds every
value. A memoised invariant is an optimisation inside one run of the
statement, and it is deliberately thrown away before the next one.

It is an easy promise to break in a reimplementation, and the break is
silent. Anywhere a planner takes a shortcut — "this subquery does not
reference the outer query, so I can evaluate it once and splice the
answer in as a literal" — it has turned the plan into a function of the
*data*, and the cache will then serve that literal to every later
execution of the same text. The measured shape of the bug, from
[fire-crab](firebird-rust-conversion.md), where exactly that fold existed:

```sql
SELECT COUNT(*) FROM D WHERE ID IN (SELECT ID FROM P);   -- 1
INSERT INTO P VALUES (2, 200); COMMIT;
SELECT COUNT(*) FROM D WHERE ID IN (SELECT ID FROM P);   -- 1, and the engine says 2
```

The outer table's rows were read fresh every time; only the *folded*
inner list was frozen — so the query looked alive while answering from a
snapshot taken minutes earlier. The same fold in an `UPDATE ... SET N =
(SELECT MAX(V) FROM P)` stored the first execution's value for ever.

Two lessons generalise past this one bug. First, the question to ask of
every plan-time shortcut is **"what did the planner read that the schema
does not decide?"** — a count, a row, a clock reading, a lookup table
built from a scan. Second, the answer must be recorded *by the planner*,
not inferred from the statement's text: a subquery can arrive from a
[view](schemas-and-name-resolution.md) body, so a text carrying no
`SELECT` of its own can still produce a plan that read rows. The fix that
matches the cache's own contract is to let such a plan be built and then
refuse to keep it — the statement re-plans on every execution, exactly as
it did before the cache existed, and correctness stops depending on
whether the cache happened to hold a hit.

## Invalidation is a sledgehammer

A cached plan is only valid while the metadata it was compiled against is unchanged. [The metadata cache](metadata-cache.md) solves its own version of this problem with fine precision: per-object version chains, transaction-stamped, invalidated by a blocking AST carrying a single transaction number.

The statement cache does nothing of the kind. From [`dfw.epp`](extern/firebird/src/jrd/dfw.epp#L1458), in the deferred-work-at-commit path:

```cpp
auto* dsql = tdbb->getAttachment()->att_dsql_instance;
if (dsql && dsql->dbb_statement_cache)
    dsql->dbb_statement_cache->purgeAllAttachments(tdbb);
```

The guard above it is only that the transaction has deferred metadata work at all. **Any DDL commit purges the entire statement cache of every attachment** — no analysis of which statements depend on the changed object, no attempt at selective invalidation. Creating an unrelated table throws away the compiled form of every statement in the database.

[`purgeAllAttachments()`](extern/firebird/src/dsql/DsqlStatementCache.cpp#L242) reaches the other attachments the way everything else in this engine does:

```cpp
purge(tdbb, false);

Lock tempLock(tdbb, 0, LCK_dsql_statement_cache);

if (!LCK_lock(tdbb, &tempLock, LCK_PW, LCK_WAIT))   // notify others
    status_exception::raise(tdbb->tdbb_status_vector);

LCK_release(tdbb, &tempLock);
```

Purge locally, then take [`LCK_dsql_statement_cache`](extern/firebird/src/jrd/lck.h#L78) in protected-write to conflict with everyone else's lock and fire their blocking ASTs, each of which calls `purge()`. The lock carries no data — it is the same doorbell pattern as the [profiler's remote listener](profiler.md#profiling-somebody-elses-attachment) and the [metadata cache's invalidation](metadata-cache.md#invalidation-across-processes), used for the third time in this collection.

Is the bluntness defensible? On the evidence, mostly yes. Selective invalidation requires a dependency map from cached statements to metadata objects, which is exactly the bookkeeping `RDB$DEPENDENCIES` maintains for *stored* objects at considerable cost — and DDL on a production database is rare, while the recompilation it forces is bounded and self-healing. The cost, quantified in the live section below, is that a workload which interleaves DDL with queries gets no benefit from the cache at all. Schema-migration tooling and applications that create temporary tables are the cases to watch.

```mermaid
flowchart TB
    PREP["PREPARE 'SELECT ...'"]

    PREP --> K1["buildStatementKey()<br/>dialect · internal · debug<br/>+ charSetId<br/>+ text verbatim<br/>+ every search-path entry"]

    K1 --> LOOK{"map.get(key)"}
    LOOK -->|miss| COMPILE["full prepare:<br/>parse · resolve names · optimize"]
    COMPILE --> INS["insert entry<br/>record size, verifyKey"]

    LOOK -->|hit| K2["buildVerifyKey()<br/>caller's granted roles"]
    K2 --> VC{"role-set seen<br/>on this entry?"}
    VC -->|yes| REUSE["reuse compiled statement<br/>no access check"]
    VC -->|no| VA["verifyAccess()<br/>then memoize role-set"]
    VA --> REUSE

    INS --> LISTS
    REUSE --> LISTS
    subgraph LISTS["two lists"]
        ACT["active — held by someone<br/>not evictable, not counted"]
        INACT["inactive — LRU<br/>counted against MaxStatementCacheSize (2 MB)"]
        ACT <--> INACT
    end

    INACT -->|"over budget"| SHRINK["shrink(): evict from front"]

    DDL["any DDL commit<br/>(TRA_deferred_meta)"] --> PURGE["purgeAllAttachments()"]
    PURGE --> LOCAL["purge this attachment"]
    PURGE --> BELL["LCK_dsql_statement_cache PW<br/>doorbell → others' blockingAst → purge"]
    LOCAL -.->|"everything, unconditionally"| LISTS
    BELL -.-> LISTS
```

*Figure 1: Two keys on the way in, two lists in residence, and one indiscriminate purge on any DDL commit.*

---

## What `MON$COMPILED_STATEMENTS` is not

`MON$COMPILED_STATEMENTS` arrived in ODS 13.1 and is usually mentioned in the same breath as the statement cache. They are not the same thing, and conflating them will mislead you.

The table is populated in [`Monitoring.cpp`](extern/firebird/src/jrd/Monitoring.cpp#L1737) by walking `attachment->att_requests` — the JRD requests currently attached to each connection. It reports compiled `Statement` objects reachable from live requests, with their SQL text and explained plan. It does **not** enumerate `DsqlStatementCache`, and an entry sitting inactive in the cache waiting for a future hit does not appear in it.

This is confirmed by experiment below: after executing two statements whose compiled forms are certainly cached, `MON$COMPILED_STATEMENTS` contains only the monitoring query itself.

The practical consequence is worth stating plainly: **there is no monitoring view of the statement cache.** You cannot ask how many statements are cached, how much of the 2 MB budget is used, or what the hit rate is. The cache's behaviour has to be inferred from timing, which is how the demonstrations below work — and it is the clearest gap in this subsystem relative to its peers, all three of which expose their caches through some catalog or view.

---

## Live demonstrations

Captured against a running Firebird 6 server (`LI-T6.0.0.2076`, engine 6.0.0), default `MaxStatementCacheSize` of 2 MB. Because there is no view onto the cache, every measurement is a timing comparison run three times.

### Hits versus misses

The cache saves *compilation*, so the effect scales with how much compilation a statement needs. Two hundred executions of a six-way self-join — heavy to optimize, trivial to execute — prepared from one connection, comparing identical text against text that differs by one literal each time:

| 200 × six-way self-join | Elapsed |
|---|---|
| Identical text (all but the first prepare should hit) | 0.10 s · 0.10 s · 0.09 s |
| Distinct text (all misses) | 0.15 s · 0.15 s · 0.15 s |

Roughly 60% more work when every prepare must recompile. For a trivial statement (`SELECT COUNT(*) ... WHERE ID > 0`) the same comparison at 400 iterations gives 0.11 s against 0.13 s — real, but small. The cache is worth most exactly where compilation is expensive, which is the case it exists for.

### Unrelated DDL throws the cache away

The claim from `dfw.epp` is that *any* DDL commit purges *everything*. Three runs of 100 iterations each, on the same connection:

| Run | What it does | Elapsed |
|---|---|---|
| **A** | 100 × heavy statement, no DDL | 0.09 s · 0.08 s |
| **C** | 100 × `CREATE TABLE UNRELATED_n` + `COMMIT`, no queries | 3.61 s |
| **B** | 100 × (`CREATE TABLE` + `COMMIT` + heavy statement) | 4.23 s |

Subtracting the DDL's own cost, the 100 heavy statements cost about **0.62 s** in run B against **0.085 s** in run A — roughly seven times more, for identical statement text on the same connection. The only difference is that each prepare in B was preceded by a commit creating a table that the statement never references.

That is the unconditional purge, visible. (The subtraction is an approximation — B and C are separate runs and the catalog grows during both — but the effect is an order of magnitude larger than any plausible error in it.)

### The cache is invisible

After executing two statements on a connection, querying the monitoring table:

```sql
SELECT MON$COMPILED_STATEMENT_ID, MON$SQL_TEXT, MON$EXPLAINED_PLAN
  FROM MON$COMPILED_STATEMENTS ORDER BY 1;
```

returns exactly one row — the `SELECT ... FROM MON$COMPILED_STATEMENTS` query itself, complete with its own explained plan:

```
Select Expression
    -> Sort (record length: 52, key length: 12)
        -> Table "SYSTEM"."MON$COMPILED_STATEMENTS" Full Scan
```

The two statements executed a moment earlier, whose compiled forms are in the cache, are absent. `att_requests` is what the table walks, and nothing holds a request for them any more.

### A note on what could not be shown

The search-path component of the cache key is unambiguous in the source but could not be demonstrated live, precisely because of the gap above: with no view onto the cache, there is no way to observe that `SELECT ORIGIN FROM CUSTOMERS` under `APP, PUBLIC` and the same text under `PUBLIC` occupy two entries rather than one. The behavioural consequence — that the two resolve to different tables — is demonstrated in [the schemas document](schemas-and-name-resolution.md#resolution-follows-the-path-in-order); that they are separately cached rests on `buildStatementKey()` alone.

---

## Comparison: PostgreSQL, MySQL, SQLite

| | **Firebird** | **PostgreSQL** | **MySQL** | **SQLite** |
|---|---|---|---|---|
| **Scope** | Per database, shared across attachments | Per session (prepared statements); `plan_cache_mode` | Per server (prepared statements per session) | Per connection |
| **Keyed on raw text?** | Yes — verbatim, no normalization | Explicit `PREPARE` name, not text | Explicit `PREPARE`, plus text for the (removed) query cache | Explicit `sqlite3_prepare` handle |
| **Implicit text-based reuse** | **Yes** — any repeated text hits | No — you must `PREPARE` | No | No |
| **Namespace in the key** | **Yes** — full search path | `search_path` affects plan caching; revalidated on invalidation | — | — |
| **Cross-user sharing** | Yes, with per-role-set access re-verification | No — plans are session-local | No | No |
| **Invalidation** | **Any DDL purges everything, all attachments** | Selective, via relcache/syscache invalidation messages | — | `SQLITE_SCHEMA` → automatic re-prepare |
| **Budget** | `MaxStatementCacheSize`, 2 MB, per database | Per-session plan storage; no global cap | — | — |
| **Observable** | **No view** | `pg_prepared_statements` | `performance_schema` | — |

Two rows carry the argument, and they cut in opposite directions.

**Implicit reuse is Firebird's advantage.** PostgreSQL caches plans for statements you explicitly `PREPARE`, and for PL/pgSQL statements, but two identical ad-hoc queries sent by an application that does not use prepared statements are parsed and planned twice. Firebird hits its cache on the text alone, so a naive application that concatenates the same SQL repeatedly benefits without changing a line — which, given how much application code works exactly that way, is a real practical win. It is also why the key must be so careful: the cache is doing something the application never asked for, so it must be certain the reuse is safe. Hence the search path in the key and the role-set re-verification.

**Invalidation is Firebird's weakness.** PostgreSQL tracks dependencies and invalidates the affected cached plans, revalidating them on next use; the rest of the cache survives. Firebird discards everything, in every attachment, on any DDL commit. For a stable schema this never matters. For a workload that mixes DDL with queries — migrations, tooling, applications creating temporary tables — it means the cache contributes nothing, at a measured cost of roughly 7× on statement preparation in the demonstration above.

**MySQL** removed its text-keyed query cache in 8.0 for reasons of contention and invalidation cost, which is worth noting alongside Firebird's design: a shared, text-keyed cache is exactly the structure MySQL abandoned. Firebird's is a cache of *compiled statements*, not of *results*, so it does not carry the correctness burden that sank MySQL's — but the invalidation-is-hard lesson is the same one, and Firebird's answer to it is to not attempt precision at all. **SQLite** re-prepares on schema change and keeps nothing across connections, which for an embedded engine is the whole requirement.

Firebird's distinguishing choice, stated plainly: **it is the only one of the four that reuses a compiled statement on raw text alone, and the only one whose cache key contains the namespace search path — the two facts being the same fact, because implicit reuse is only safe if the key captures everything that changes what the text means.**

---

## Hands-on: samples, tests and debugging

### C++ sample — [`samples/cpp/stmt_cache.cpp`](samples/cpp/stmt_cache.cpp)

Since [the cache is invisible](#what-moncompiled_statements-is-not), the sample does what this document's own demonstrations do: it infers hits and misses from prepare timings, using a statement that is heavy to *compile* (a six-way self-join — a large join-order search) and never executed — every loop is `prepare` + `free` only. Four runs turn three claims from [the key section](#the-key-what-makes-two-statements-the-same) and [the invalidation section](#invalidation-is-a-sledgehammer) into numbers: identical text hits; text differing **only in trailing whitespace** misses exactly as hard as text differing in a literal (the key is the text *verbatim* — run 2 is the "no normalization" claim, proved); and identical text re-prepared after an unrelated `RECREATE TABLE` commit misses every time (the sledgehammer purge — run 4 times only the prepares, not the DDL).

```sh
cmake -B build samples && cmake --build build
./build/stmt_cache               # default: inet://localhost//tmp/fbhandson/stmt_cache.fdb
```

Verified output:

```text
1. identical text            100 prepares:    7.2 ms  (0.07 ms/prepare) - hits
2. + i trailing spaces       100 prepares:  172.6 ms  (1.73 ms/prepare) - misses
3. distinct literal          100 prepares:  172.2 ms  (1.72 ms/prepare) - misses
4. identical text after DDL  100 prepares:  185.3 ms  (1.85 ms/prepare) - misses
```

A cache hit costs 0.07 ms; a compile costs ~1.7 ms — 20×. Runs 2 and 3 being indistinguishable is the equivalence result: a trailing space and a changed literal are equally "a different statement". Run 4 matching them is the purge: the text is byte-identical to run 1, and only the interleaved DDL commit separates 0.07 from 1.85 ms.

### fb-cpp sample — [`samples/fb-cpp/stmt_cache.cpp`](samples/fb-cpp/stmt_cache.cpp)

The same four timing runs through [fb-cpp](https://github.com/asfernandes/fb-cpp) (vendored at [`extern/fb-cpp`](extern/fb-cpp)), the modern C++20 wrapper over the OO API. The instructive diff is the statement lifetime: the `prepare` + `free` pair the OO-API sample spells out collapses into one object — constructing a `Statement` prepares (metadata request included), letting it fall out of scope frees — so "prepare once" is literally a braced temporary, `Statement{att, tra, sql};`. The server-side cache neither knows nor cares which wrapper is calling: the key is still the text verbatim, and the timings prove it from one abstraction level up.

```sh
cmake -B build samples && cmake --build build   # needs libboost-dev + libboost-filesystem-dev
./build/fbcpp_stmt_cache
```

Verified: identical text hits at 0.03 ms/prepare; the three miss runs cost 0.84, 1.64 and 1.03 ms/prepare — trailing spaces, changed literal and post-DDL re-prepare all pay a full compile (28–55× the hit), though this run's miss timings spread more than the OO-API sample's near-identical trio; the hit-versus-miss gap, not the exact miss cost, is the reproducible signal.

### JavaScript sample — [`samples/nodejs/stmt_cache.js`](samples/nodejs/stmt_cache.js)

The same experiment where the driver forces a limitation worth knowing: node-firebird cannot prepare without executing (each `query()` is allocate + prepare + execute + drop), so every timing includes execution — which is why the sample's join is nearly free to run. Verified (`cd samples/nodejs && node stmt_cache.js`): identical text 2.42 ms/query, whitespace-varied 4.28 ms/query — the ~1.9 ms delta is the same compile cost the C++ run isolated. The DDL-interleaved run reports 35 ms/query, but that figure includes the `RECREATE TABLE` itself; the honest comparison is runs 1 vs 2.

### Rust sample — [`samples/rust/src/bin/stmt_cache.rs`](samples/rust/src/bin/stmt_cache.rs)

The same experiment through [rsfbclient](https://github.com/fernandobatels/rsfbclient), Rust's Firebird client (`cd samples/rust && cargo run --bin stmt_cache`) — with a wrinkle neither C++ twin has: there are *two* statement caches in play. rsfbclient keeps its own client-side LRU cache of prepared statements, per connection, keyed — like the server's — by the verbatim SQL text (`stmt_cache_size(n)` on the builder, default 20). With that cache on, a repeated `query()` sends no prepare at all, so the server cache — this document's subject — is invisible behind it. The sample therefore adds a run 0 with the client cache at its default, then opens the probe connection with `stmt_cache_size(0)` so every `query()` really prepares. Like the node-firebird twin, this one times `query()`, which prepares and executes in one call; unlike the JavaScript twin, run 4 times only the `query()` call, keeping the interleaved `RECREATE TABLE` (issued from a second connection) out of the figure.

Verified: run 0 (client cache on) costs 0.26 ms/query with no prepare sent; run 1 (client cache off, identical text) 0.34 ms/query — server hits; trailing spaces and distinct literals miss at 1.10 and 0.91 ms/query, and byte-identical text after each DDL commit misses at 1.48 ms/query. The hit-versus-miss gap is ~3–4× here rather than C++'s 20×, because every rsfbclient timing includes an execution — but the ordering is the same, and run 0 sitting *below* run 1 shows the client cache shaving off even the cheap server-hit prepare.

### Free Pascal sample — [`samples/fpc/stmt_cache.pas`](samples/fpc/stmt_cache.pas)

The same four timing runs through [fbintf](https://github.com/MWASoftware/fbintf) (vendored at [`extern/fbintf`](extern/fbintf)), MWA Software's Firebird Pascal API — the layer under IBX, driving the same libfbclient behind COM-style reference-counted interfaces (`make -C samples/fpc bin/stmt_cache && samples/fpc/bin/stmt_cache`). Where the Rust section above had to *disable* rsfbclient's client-side LRU before it could see the server, fbintf is the clean opposite: it keeps no client-side statement cache at all — grep `extern/fbintf/client` and there is none; every `Att.Prepare(Tr, sql)` builds a fresh `TFB30Statement` and sends a real dsql prepare — so the timings probe the server DSQL cache with nothing in the way. And unlike both node-firebird and rsfbclient, fbintf *can* prepare without executing, so the methodology is exactly the C++ twins': the heavy six-way self-join is compiled `N` times and never run, with "prepare once" being a local `IStatement` whose scope exit drops the refcount and frees the handle.

Verified: identical text hits at 0.06 ms/prepare; trailing spaces and distinct literals miss at 0.84 and 0.81 ms/prepare (a ~14× gap, with no execution cost diluting it), and byte-identical text after each unrelated `RECREATE TABLE` + commit misses at 1.32 ms/prepare — the DDL purge costing more than an ordinary miss, same ordering as every twin above.

### Python sample — [`samples/python/stmt_cache.py`](samples/python/stmt_cache.py)

The same four timing runs through [firebird-driver](https://github.com/FirebirdSQL/python3-driver), the FirebirdSQL project's own Python driver over libfbclient's OO API (`python3 samples/python/stmt_cache.py`). It sits with fbintf on the clean side of the wrapper split: no client-side statement cache to disable, and a real prepare-without-execute — `Cursor.prepare(sql)` returns a `Statement` (input/output metadata decoded into Python descriptors) and `Statement.free()` releases it — so the methodology is exactly the C++ twins'. The instructive cost is the binding's own: a hit is 0.3 ms here against 0.07 ms from C++, the difference being Python + ctypes work per prepare (profiling shows ~22 status checks and the metadata descriptors built on every call), which narrows the hit-versus-miss ratio to ~4–5× without hiding it.

Verified output:

```text
1. identical text             100 prepares:   31.9 ms  (0.32 ms/prepare) - hits
2. + i trailing spaces        100 prepares:  160.6 ms  (1.61 ms/prepare) - misses
3. distinct literal           100 prepares:  144.1 ms  (1.44 ms/prepare) - misses
4. identical text after DDL   100 prepares:  333.0 ms  (3.33 ms/prepare) - misses
```

Same ordering as every twin: trailing spaces and a changed literal miss alike, and byte-identical text after each unrelated `RECREATE TABLE` + commit misses hardest. One run on a busy machine reported 1.16 ms/prepare for run 1 — timings are only meaningful on a quiet server, which is why the samples compare runs within one process rather than absolute numbers.

### Go sample — [`samples/go/stmt_cache/main.go`](samples/go/stmt_cache/main.go)

The same four timing runs through [firebirdsql](https://github.com/nakagami/firebirdsql), a pure-Go implementation of the wire protocol behind `database/sql` (`cd samples/go && go run ./stmt_cache`). It too sits on the clean side of the wrapper split: `database/sql` keeps no statement cache of its own, `tx.Prepare` is a real prepare-without-execute (`op_allocate` + `op_prepare` with the metadata request) and `Stmt.Close` sends `op_free_statement(DSQL_drop)`. Two `database/sql` details shape the sample. The prepares run inside an explicit `Tx`, because in the driver's autocommit mode every `Stmt.Close` would also `COMMIT RETAINING`. And while that `Tx` is open it owns the (pinned) connection, so run 4's `RECREATE TABLE` comes from a *second attachment* — which sharpens the lesson rather than blurring it: the cache is per-database, so another attachment's DDL commit (here an autocommit `COMMIT RETAINING`, which runs the deferred work too) purges this attachment's entries. With no libfbclient and no interpreter in between, a hit costs 0.17 ms — closer to the C++ twins than to the Python one.

Verified output:

```text
1. identical text             100 prepares:   16.8 ms  (0.17 ms/prepare) - hits
2. + i trailing spaces        100 prepares:  115.7 ms  (1.16 ms/prepare) - misses
3. distinct literal           100 prepares:  114.3 ms  (1.14 ms/prepare) - misses
4. identical text after DDL   100 prepares:  288.9 ms  (2.89 ms/prepare) - misses
```

### Java sample — [`samples/java/src/main/java/fbsamples/StmtCache.java`](samples/java/src/main/java/fbsamples/StmtCache.java)

The same four timing runs through [Jaybird](https://github.com/FirebirdSQL/jaybird), the FirebirdSQL project's JDBC driver, on its default pure-Java wire protocol (`cd samples/java && mvn -q compile exec:exec -Dsample=StmtCache`). Jaybird sits on the clean side of the wrapper split. `Connection.prepareStatement()` is a real prepare-without-execute (`op_allocate` + `op_prepare` with the describe request), `close()` frees the handle, and the driver keeps no client-side statement cache. Statement pooling in Java belongs to the connection pool (or `javax.sql` pooled data sources), not to the driver. Two JDBC details shape the sample. The prepares run in one manual-commit transaction, so, as in the Go twin, run 4's `RECREATE TABLE` comes from a *second attachment* in auto-commit, and its commit purges this attachment's entries because the cache is per-database. The JVM also needs a warm-up: the sample first prepares a trivial statement 2,000 times so that run 1 times the server, not Jaybird's own class loading and JIT compilation. A hit then costs ~0.3 ms, close to the Python twin and above the pure-Go 0.17 ms.

Verified output (second of two consecutive runs; the first gave 0.42 / 1.67 / 1.47 / 4.25 ms per prepare, with the same ordering):

```text
1. identical text             100 prepares:   31.4 ms  (0.31 ms/prepare) - hits
2. + i trailing spaces        100 prepares:  127.8 ms  (1.28 ms/prepare) - misses
3. distinct literal           100 prepares:  133.9 ms  (1.34 ms/prepare) - misses
4. identical text after DDL   100 prepares:  521.1 ms  (5.21 ms/prepare) - misses
```

### C# sample — [`samples/csharp/Samples/StmtCache.cs`](samples/csharp/Samples/StmtCache.cs)

The same four timing runs through [FirebirdClient](https://github.com/FirebirdSQL/NETProvider) (`FirebirdSql.Data.FirebirdClient`), the FirebirdSQL project's ADO.NET provider, on its default managed wire protocol (`cd samples/csharp && dotnet run -- StmtCache`). Like Jaybird, the provider sits on the clean side of the wrapper split. `FbCommand.Prepare()` is a real prepare-without-execute, `Dispose()` frees the statement handle, and the provider keeps no client-side statement cache. ADO.NET's pooling is of connections, not statements, so nothing stands between the timings and the server's cache. The shape matches the Java and Go twins: the prepares run in one explicit `FbTransaction`, run 4's `RECREATE TABLE` comes from a *second attachment* that auto-commits, and the .NET JIT is warmed with 2,000 prepares of a trivial text so that run 1 times the server. A hit costs 0.15–0.24 ms, between the pure-Go twin and Jaybird.

Verified output (second of two consecutive runs; the first gave 0.24 / 1.22 / 1.15 / 4.67 ms per prepare, with the same ordering):

```text
1. identical text             100 prepares:   14.8 ms  (0.15 ms/prepare) - hits
2. + i trailing spaces        100 prepares:  112.7 ms  (1.13 ms/prepare) - misses
3. distinct literal           100 prepares:  112.2 ms  (1.12 ms/prepare) - misses
4. identical text after DDL   100 prepares:  248.4 ms  (2.48 ms/prepare) - misses
```

### Things to try

- Change run 2 to vary *case* instead of whitespace (`Select` / `sElect`…) — same misses, same reason.
- Reconnect between runs 1 and 2: the cache is per-**database**, not per-attachment, so a second attachment's first prepare of the warm text already hits. (Two roles sharing one entry pay `verifyAccess()` once each — invisible to timing at this scale, but the mechanism is [above](#the-second-key-sharing-across-users-without-sharing-privileges).)
- Set `MaxStatementCacheSize = 0` for the scratch database in `databases.conf` (on your own server, not the shared demo one) and watch run 1 slow to run-3 speed — `isActive()` is just `maxCacheSize > 0`.
- Replace the `RECREATE TABLE` in run 4 with `COMMENT ON TABLE unrelated IS 'x'` — still DDL, still a full purge?

### Debugging this in C++ (gdb)

With a [debug build of the engine](debugging-firebird.md), every function this document quotes is a breakpoint:

```gdb
break Jrd::DsqlStatementCache::buildStatementKey   # src/dsql/DsqlStatementCache.cpp:256 — watch the key assembled byte by byte
break Jrd::DsqlStatementCache::getStatement        # DsqlStatementCache.cpp:72  — hit or miss decided here
break Jrd::DsqlStatementCache::putStatement        # DsqlStatementCache.cpp:116 — a miss being inserted
break Jrd::DsqlStatementCache::shrink              # DsqlStatementCache.cpp:314 — LRU eviction when over the 2 MB budget
break Jrd::DsqlStatementCache::purgeAllAttachments # DsqlStatementCache.cpp:242 — the DDL sledgehammer
```

Running the sample under these breakpoints narrates the output: run 1 stops in `getStatement` a hundred times and `putStatement` never; run 2 alternates `getStatement` (miss) and `putStatement` on every iteration — print the key with `p key->c_str()` in `buildStatementKey` and the trailing spaces are right there in the bytes, along with the flags byte, charset id and search-path entries before and after the text. Run 4 additionally lands in `purgeAllAttachments` once per `RECREATE TABLE` commit, called from `DFW_perform_work` (`src/jrd/dfw.epp:1458`); the backtrace at that stop *is* Figure 1's bottom edge, and stepping into it shows the `LCK_dsql_statement_cache` doorbell being rung for the other attachments. The [debugging guide](debugging-firebird.md) covers attaching to the engine that serves the sample.

---

## Further reading

- [`src/dsql/DsqlStatementCache.h`](https://github.com/FirebirdSQL/firebird/blob/master/src/dsql/DsqlStatementCache.h) / [`.cpp`](https://github.com/FirebirdSQL/firebird/blob/master/src/dsql/DsqlStatementCache.cpp) — the whole subsystem in about 500 lines: both key builders, the two lists, `shrink()` and `purgeAllAttachments()`.
- [`src/jrd/dfw.epp`](https://github.com/FirebirdSQL/firebird/blob/master/src/jrd/dfw.epp) — `DFW_perform_work`, where any deferred metadata change triggers the purge.
- [`src/jrd/Monitoring.cpp`](https://github.com/FirebirdSQL/firebird/blob/master/src/jrd/Monitoring.cpp) — what `MON$COMPILED_STATEMENTS` actually walks.
- [Firebird 5 release notes](https://firebirdsql.org/file/documentation/release_notes/html/en/5_0/rlsnotes50.html) — the feature announcement and `MaxStatementCacheSize`.
- [PostgreSQL: plan caching and `plan_cache_mode`](https://www.postgresql.org/docs/current/sql-prepare.html) · [`pg_prepared_statements`](https://www.postgresql.org/docs/current/view-pg-prepared-statements.html)
- [MySQL: why the query cache was removed](https://dev.mysql.com/doc/refman/8.0/en/query-cache.html)
- [SQLite: `sqlite3_prepare_v2()` and schema changes](https://www.sqlite.org/c3ref/prepare.html)

---

*Companion documents: [Schemas and Name Resolution](schemas-and-name-resolution.md) · [The Metadata Cache](metadata-cache.md) · [Query Optimizer and Execution Engine](query-optimizer-and-execution.md) · [BLR, the Binary Language Representation](blr-intermediate-language.md) · [Monitoring and Performance Tuning](monitoring-and-tuning.md) · [Security Architecture](security-architecture.md) · [Reading Guide](READING-GUIDE.md)*
