# fire-crab: Converting the Firebird Engine to Rust

This collection has a practical continuation: [**fire-crab**](https://github.com/mariuz/fire-crab), vendored at
[`extern/fire-crab`](extern/fire-crab), an incremental conversion of the Firebird 6 engine from C++ to Rust. It uses
these forty-four documents as its guidebook and their hands-on samples as test cases.

It began by decoding the header page of a database file. Today it is a server that `isql`, `gbak`, `gfix` and the
Firebird drivers connect to, and the two servers read each other's files. It is an experiment and not a replacement for
Firebird: what it has not converted it refuses.

## Why a conversion, and why from this paper

The engine is on the order of a million lines of C++. Rewriting such a system in one go loses what makes Firebird
valuable, thirty years of accumulated correctness. So fire-crab works by three rules:

1. **Every converted piece is checked against the C++ engine when it is written.** The same input goes to both servers,
   and the answers, the errors, the catalog or the bytes of the file are compared.
2. **The C++ source is the specification, and this paper is the map to it.** A subsystem's document says what that part
   of the engine does. The conversion reads it first, then the C++, then writes Rust that names the source it came from.
3. **Refuse, never guess.** Where the engine's answer is not known, the server raises an error. A wrong answer counts as
   worse than a refusal.

The samples serve as test data: the BLR samples' byte dumps, the transaction samples' conflicts and the on-disk
samples' header values were expected outputs before any test was written for them.

## Where it stands

Measured with v0.5.105 on 2027-01-02, against Firebird LI-T6.0.0.2182:

| | |
|---|---|
| Firebird's own test suite, [firebird-qa](https://github.com/FirebirdSQL/firebird-qa) | 1,624 of 2,892 tests pass (56.2%); the engine itself passes 85.7% of them on the same setup |
| fire-crab's own gates | 724, with 32,115 checks that give the engine's answer |
| Code | 17 crates, 356,000 lines of Rust, tests included |

Current figures are on the [status page](https://mariuz.github.io/fire-crab/), and what each release changed is in the
[changelog](https://github.com/mariuz/fire-crab/blob/master/CHANGELOG.md).

How a statement runs, beside the engine's own route:

```mermaid
flowchart LR
    SQL[SQL text] --> DSQL["dsql<br/>SQL to BLR"]
    DSQL --> OPT["opt<br/>access paths, join order"]
    OPT --> EXE["exe<br/>runs the BLR"]
    DSQL -. shape not compiled .-> INT["wire<br/>older interpreter"]
    EXE -. shape not converted .-> INT
    INT -. not known .-> ERR[refused]
    EXE --> ODS["ods, cch, pio<br/>records, indexes, pages"]
    INT --> ODS
```

The solid route is the engine's: the compiler writes the BLR the engine would store, byte for byte, and the executor
runs it. The interpreter came first and still answers what the compiled route does not take. Moving the rest over is the
first item of the [roadmap](https://github.com/mariuz/fire-crab/blob/master/docs/roadmap.md).

## Conversion pointers: document → C++ → Rust

The full table is
[fire-crab's subsystem map](https://github.com/mariuz/fire-crab/blob/master/docs/subsystem-map.md). In reading order for
someone joining:

| To convert | Read here first | Then the C++ | Crate | State |
|---|---|---|---|---|
| Pages, records, compression | [on-disk-structure](on-disk-structure.md) | `ods.h`, `sqz.cpp`, `dpm.epp` | `ods` | done, read and written |
| Catalog, metadata cache | [catalog-bootstrap](catalog-bootstrap.md), [metadata-cache](metadata-cache.md) | `ini.epp`, `met.epp`, `dfw.epp` | `ods`, `wire` | done; some DDL is refused |
| Indexes | [indexing-and-full-text-search](indexing-and-full-text-search.md) | `btr.cpp`, `btn.cpp` | `ods` | done |
| Blobs | [blob-handling](blob-handling.md) | `blb.cpp` | `blb` | done but for most filters |
| Transactions, record versions | [transactions-and-concurrency](transactions-and-concurrency.md) | `tra.cpp`, `vio.cpp` | `ods`, `exe`, `wire` | done |
| Garbage collection and sweep | [garbage-collection-and-sweep](garbage-collection-and-sweep.md) | `vio.cpp` | `ods`, `wire` | done, not yet in the background |
| Page cache, careful writes | [page-cache-coherency](page-cache-coherency.md), [careful-writes-and-crash-safety](careful-writes-and-crash-safety.md) | `cch.cpp` | `cch`, `pio` | within one process; no eviction under memory pressure |
| Locks | [lock-manager](lock-manager.md) | `lock.cpp`, `lck.cpp` | `lck` | within one process |
| SQL to BLR | [grammar-and-parser](grammar-and-parser.md), [blr-intermediate-language](blr-intermediate-language.md) | `src/dsql/` | `dsql` | most queries, writes and routines |
| Optimizer and execution | [query-optimizer-and-execution](query-optimizer-and-execution.md) | `optimizer/`, `recsrc/`, `exe.cpp` | `opt`, `exe` | most shapes; merge joins are missing |
| Wire protocol and login | [firebird-wire-protocol](firebird-wire-protocol.md), [security-architecture](security-architecture.md) | `src/remote/`, `src/auth/` | `wire`, `auth` | the server side; the batch API is missing |
| Services, trace, events | [services-api](services-api.md), [trace-and-audit](trace-and-audit.md), [firebird-events](firebird-events.md) | `svc.cpp`, `trace/`, `event.cpp` | `svc`, `wire`, `evt` | repair, validate and some records are missing |
| Backup and restore | [backup-and-recovery](backup-and-recovery.md) | `src/burp/`, `nbak.cpp` | `burp`, `ods` | done, in both directions |
| Monitoring tables | [monitoring-and-tuning](monitoring-and-tuning.md) | `Monitoring.cpp` | `wire` | the statistics are empty |
| Schemas, replication, encryption, UDRs | [schemas-and-name-resolution](schemas-and-name-resolution.md), [replication-architecture](replication-architecture.md), [extensibility](extensibility.md) | `replication/`, `CryptoManager.cpp` | | one schema only; the others are not started |

## What the conversion taught

Several documents here gained a section from it, because a second implementation finds rules the source does not state
in one place. Four that shaped the method:

**A rule that fits every case measured is not yet a law.** One early round replaced an observation about which of several
child tables the engine checks first by a sharper rule, with seven measured cases as proof. All seven had the deciding
child in the same position, so none could tell the new rule from the old, and the engine followed neither. The case that
decides is one chosen because the candidate rules answer it differently.

**The engine's invented names are drawn, not derived.** Relation ids, automatic domains, index names and `INTEG_<n>` come
from generators that only move forward. Deriving them from what exists agrees until the first `DROP`. The order they are
drawn in is described in
[catalog-bootstrap](catalog-bootstrap.md#the-order-a-counter-is-drawn-in-is-not-the-order-you-wrote).

**A shortcut that cannot express a case must decline it.** A faster path that approximates cannot be told from one that
answers, until someone compares. Each optimization therefore names the shapes it takes and leaves the rest to the slower
path.

**A gate proves something only if it has failed.** Each new gate is first run on the build before the change.

## Ground rules of the code

Explicit little-endian decoding in place of structures laid over a buffer, `Option` and `Result` in place of a zero
returned for an error, and no async runtime. They are explained in
[fire-crab's methodology](https://github.com/mariuz/fire-crab/blob/master/docs/methodology.md).

The code outside this repository is the ICU4X family of crates (`icu_collator`, `icu_normalizer`, `icu_properties` and
their data providers). Firebird's `UNICODE` collations are ICU's, and their tables are data, not something to convert.
The two rules for using such keys are in
[internationalization](internationalization.md#two-laws-of-an-icu-collation-read-off-the-engine).

## Hands-on

```sh
git submodule update --init extern/fire-crab
cd extern/fire-crab
cargo build --release
./target/release/fcwire serve 127.0.0.1:3051 SYSDBA masterkey
```

From another terminal, with Firebird's own `isql -q -i first.sql`, where `first.sql` is:

```sql
CREATE DATABASE '127.0.0.1/3051:/tmp/fbhandson/fc.fdb' USER 'SYSDBA' PASSWORD 'masterkey';
CREATE TABLE T (ID INTEGER PRIMARY KEY, NAME VARCHAR(20));
COMMIT;
INSERT INTO T VALUES (1, 'written by Rust');
COMMIT;
SET PLAN ON;
SELECT * FROM T WHERE ID = 1;
```

```
PLAN ("PUBLIC"."T" INDEX ("PUBLIC"."RDB$PRIMARY1"))

          ID NAME                 
============ ==================== 
           1 written by Rust      
```

Stop the server, and let Firebird's own tools judge the file:

```sh
gfix -v -full -user SYSDBA /tmp/fbhandson/fc.fdb                        # prints nothing: no errors
GSTAT=/opt/firebird/bin/gstat qa/diff-gstat.sh /tmp/fbhandson/fc.fdb    # OK   /tmp/fbhandson/fc.fdb
```

`qa/diff-gstat.sh` compares the header as `fcstat` and `gstat` read it. Any database made by this paper's samples is a
test case for it, and a `DIFF` line is a bug in the conversion.

`qa/probe.sh` runs one script on both servers and prints `SAME`, or both outputs. `qa/backlog.sh` runs the statements
known to differ. How the tests work is in
[fire-crab's test guide](https://github.com/mariuz/fire-crab/blob/master/docs/qa-and-benchmarks.md).
