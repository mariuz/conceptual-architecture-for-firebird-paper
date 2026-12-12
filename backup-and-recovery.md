# Backup and Recovery Architecture

Backup and recovery answer two different questions. **Backup** is deliberate: how do you make a copy you can restore from — logically (a portable dump of schema and data) or physically (a copy of the bytes on disk), fully or incrementally, and can you do it while the database is live? **Recovery** is what happens after a crash or a corruption: does the engine come back consistent on its own, and what tools repair or rebuild it when it does not. This document describes both for Firebird 6 — grounded in the vendored source (`doc/README.gbak`, `doc/README.online_validation`, `src/jrd/ods.h`) and verified with a live server — and compares them with PostgreSQL, MySQL and SQLite.

It is a companion to the [main paper](README.md) and the other comparison documents, and leans on two in particular: the [on-disk-structure document](on-disk-structure.md) explains why Firebird recovers without a write-ahead log, and the [replication document](replication-architecture.md) covers the journal/replica path that doubles as disaster recovery (and how `nbackup` seeds a replica).

**Table of Contents**

* [Two axes: logical vs physical, full vs incremental](#two-axes-logical-vs-physical-full-vs-incremental)
* [gbak: logical backup](#gbak-logical-backup)
* [nbackup: physical incremental backup](#nbackup-physical-incremental-backup)
* [Crash recovery: consistency without a log](#crash-recovery-consistency-without-a-log)
* [Validation and repair](#validation-and-repair)
* [Shadows and the replica path](#shadows-and-the-replica-path)
* [Backup/recovery workflow (validated walk-through)](#backuprecovery-workflow-validated-walk-through)
* [Comparison: PostgreSQL, MySQL, SQLite](#comparison-postgresql-mysql-sqlite)
* [Discussion](#discussion)
* [Further research](#further-research)

## Two axes: logical vs physical, full vs incremental

```mermaid
flowchart TB
    DB[("live database.fdb")]
    DB -->|"gbak -b<br/>logical: schema + data as a stream"| FBK[(".fbk dump<br/>portable, cross-version,<br/>cross-platform")]
    DB -->|"nbackup -b 0<br/>physical: full page image"| L0[("level 0 .nbk")]
    DB -->|"nbackup -b 1/2...<br/>physical: only changed pages"| L1[("level N .nbk<br/>small incremental")]
    FBK -->|"gbak -c / -r"| R1[("rebuilt database<br/>fresh pages, packed indexes")]
    L0 --> MERGE{{"nbackup -r<br/>merge chain"}}
    L1 --> MERGE
    MERGE --> R2[("restored database<br/>byte-identical")]

    classDef store fill:#eef,stroke:#557;
    class FBK,L0,L1 store;
```

_Figure 1: Firebird's two backup tools — `gbak` (logical, portable, rebuilding) and `nbackup` (physical, incremental, byte-exact)_

The two tools are complementary: `gbak` produces a small, portable, *rebuilding* backup (the restore lays out fresh pages and repacks indexes — it also defragments and migrates across ODS versions); `nbackup` produces a fast, physical, *incremental* backup (only the pages that changed since the last level), ideal for large databases where a full logical dump is too slow to run often.

## gbak: logical backup

`gbak` reads the whole database through a normal connection and writes a transportable backup file (`.fbk`) containing the metadata and data as a logical stream; `gbak -c` (create) or `-r` (replace) rebuilds a database from it. Key architectural properties:

- **Online.** It backs up a live database by running in a snapshot (consistency) transaction, so it captures a coherent point-in-time image without blocking users.
- **Portable and rebuilding.** The restore recreates every page from scratch, so it **defragments** data, **rebuilds indexes**, reclaims dead-version space, and can move a database **across platforms and across a major ODS change** (the supported migration path — see the [on-disk-structure ODS table](on-disk-structure.md#ods-versions)). This makes a periodic gbak backup/restore cycle a genuine health measure, not just a copy.
- **Selective** (Firebird 4+): `-SKIP_DATA` / `-INCLUDE_DATA` patterns back up structure without (or with only some) table data.
- **Parallel** (Firebird 5): `-PARALLEL N` reads on backup and loads on restore with multiple worker threads sharing one snapshot; restore can also build indexes in parallel (`doc/README.gbak`).

Verified live on Firebird 6: `gbak -b src.fdb dump.fbk` then `gbak -c dump.fbk restored.fdb` reproduced all rows in the rebuilt database, from a 3 KB `.fbk`.

## nbackup: physical incremental backup

`nbackup` copies the database at the **page level** and supports a **multi-level incremental** scheme built on the header's difference-file mechanism. Each backup level records only the pages whose SCN (system change number, in every page header — see [on-disk structure](on-disk-structure.md#the-big-picture-one-file-many-pages)) changed since the previous level:

```mermaid
flowchart LR
    subgraph SRC["source .fdb (pages carry SCN)"]
        P["page images"]
    end
    P -->|"nbackup -b 0"| L0["level 0<br/>FULL (all pages)"]
    P -->|"nbackup -b 1"| L1["level 1<br/>pages changed since L0"]
    P -->|"nbackup -b 2"| L2["level 2<br/>pages changed since L1"]
    L0 --> RM{{"nbackup -r  (merge)"}}
    L1 --> RM
    L2 --> RM
    RM --> OUT[("restored .fdb")]
```

_Figure 2: `nbackup` incremental levels — each level captures only pages changed since the previous, restored by merging the chain in order_

Under the hood, `nbackup -b` (or `ALTER DATABASE BEGIN BACKUP`) briefly puts the main file into a **stalled** state and diverts new writes to a **difference (delta) file**, so the main file is frozen and safe to copy; `END BACKUP` merges the delta back. The header records this with `hdr_backup_mode` (`hdr_nbak_normal` / `hdr_nbak_stalled` / `hdr_nbak_merge`, from `ods.h`). Restore merges a level-0 image with each successive incremental in order.

Verified live: a level-0 backup of a database was ~2.5 MB (full), a level-1 incremental after inserting one row was only ~131 KB (just the changed pages), and `nbackup -r` merging level 0 + level 1 produced a restored database with all three rows — the incremental captured exactly the delta.

## Crash recovery: consistency without a log

This is where Firebird differs most sharply from the WAL-based engines. Firebird keeps **no write-ahead log**; instead it uses **careful write ordering** — the engine flushes pages in an order that guarantees the on-disk file is *always* in a consistent state, so there is no "replay the log to reach consistency" step (see the [on-disk-structure discussion](on-disk-structure.md#advantages-of-the-firebird-on-disk-structure)). What "recovery" means for Firebird is therefore narrower and cheaper:

- **Automatic on attach.** After a crash the file is already structurally consistent. Uncommitted work from the crashed session is simply invisible — its record versions carry a transaction id whose TIP state is not "committed", so the multi-generational visibility rules skip it, and the space is reclaimed later by garbage collection / sweep. There is no recovery phase to wait through.
- **Limbo (two-phase) transactions.** The one case needing attention is a distributed transaction that crashed between prepare and commit. `gfix -list` shows limbo transactions and `gfix -commit` / `-rollback` (or automatic recovery) resolves them.
- **Durability tuning.** `Forced Writes` (the `hdr_force_write` flag) makes commits flush synchronously; turning it off trades crash-durability for speed. `MaxUnflushedWrites` bounds how much can be buffered (see the [tuning document](monitoring-and-tuning.md#firebird-performance-tuning-knobs)).

The trade-off, stated honestly: because there is no log, Firebird has no *log-replay* point-in-time recovery the way WAL systems do. Its equivalents are `nbackup` incrementals (restore to the last increment) and the Firebird 4+ replication **journal** (replay committed changes to a replica — see the [replication document](replication-architecture.md)).

## Validation and repair

When corruption is suspected (bad hardware, a killed `Forced Writes = Off` server), Firebird has layered checks:

- **`gfix -validate -full`** — low-level consistency check of on-disk structures; can fix some minor corruptions. Verified clean on the live demo database.
- **Online validation** ([`doc/README.online_validation`](https://github.com/FirebirdSQL/firebird/blob/master/doc/README.online_validation)) — validates user tables and indexes **without exclusive access**: readers proceed, writers to the table under validation wait, garbage collection on it pauses. This lets a large production database be checked without downtime (system tables and header/PIP/TIP checks still need the offline `gfix`).
- **`gfix -mend`** + backup/restore — marks damaged records for removal and, combined with a `gbak` cycle, rebuilds a clean database from the salvageable data. A successful `gbak` backup **and restore** is itself the strongest proof a database is healthy, because it touches every record and rebuilds every index.

## Shadows and the replica path

Two more mechanisms provide continuity rather than point-in-time backup:

- **Database shadows** (`CREATE SHADOW`) — a synchronous, page-level mirror the engine maintains automatically. If the main file's disk fails, the shadow takes over. It protects against media failure, not against logical error (a bad `DELETE` is mirrored faithfully).
- **The replication journal** (Firebird 4+) — the async journal that feeds a replica is also a disaster-recovery stream: a warm read-only replica can be promoted after a primary failure (`gfix -replica none`). The full mechanism is in the [replication document](replication-architecture.md), including how `nbackup` seeds the initial replica.

## Backup/recovery workflow (validated walk-through)

A layered strategy, using the tools verified above:

1. **Nightly logical backup** for portability and defragmentation: `gbak -b -PARALLEL 4 prod.fdb nightly.fbk` (online, snapshot-consistent). Periodically **test the restore** (`gbak -c nightly.fbk test.fdb`) — an untested backup is a hope, not a backup, and the restore also proves the database is healthy.
2. **Frequent physical incrementals** for large databases: `nbackup -b 0` weekly, `nbackup -b 1` daily (only changed pages — the ~131 KB vs ~2.5 MB result above). Restore by merging the chain: `nbackup -r new.fdb level0.nbk level1.nbk ...` (the target must not already exist).
3. **Continuity** beyond backups: a database **shadow** for media failure, and/or a **replica** (replication journal) for fast failover and offloaded reads.
4. **Health checks**: `gfix -validate -full` offline, or **online validation** for large live databases, on a schedule.
5. **After a crash**: just reconnect — the file is consistent by construction; check `gfix -list` for limbo transactions only if distributed transactions are in use.

## Comparison: PostgreSQL, MySQL, SQLite

| Aspect | **Firebird** | **PostgreSQL** | **MySQL** | **SQLite** |
|---|---|---|---|---|
| Logical backup | `gbak` (online, rebuilding, parallel) | [`pg_dump` / `pg_dumpall`](https://www.postgresql.org/docs/current/backup-dump.html) | [`mysqldump`](https://dev.mysql.com/doc/refman/8.4/en/mysqldump.html) / `mysqlpump` | [`.dump`](https://sqlite.org/backup.html), [`VACUUM INTO`](https://sqlite.org/lang_vacuum.html) |
| Physical backup | `nbackup` (multi-level incremental) | [`pg_basebackup`](https://www.postgresql.org/docs/current/app-pgbasebackup.html) | [MySQL Enterprise Backup / XtraBackup](https://docs.percona.com/percona-xtrabackup/8.0/) / [MariaDB Backup](https://mariadb.com/kb/en/mariadb-backup/) | [Online Backup API](https://sqlite.org/backup.html) / file copy |
| Incremental backup | **Yes, native** (`nbackup` levels) | Via WAL archiving (differential base backups) | XtraBackup incremental | No (whole-file) |
| Point-in-time recovery | No log-replay PITR (nbackup + journal) | **Yes** ([WAL archiving + replay](https://www.postgresql.org/docs/current/continuous-archiving.html)) | **Yes** ([binlog replay](https://dev.mysql.com/doc/refman/8.4/en/point-in-time-recovery-binlog.html)) | No (file-level tools, e.g. Litestream) |
| Crash recovery basis | **Careful writes — no log** | [WAL replay](https://www.postgresql.org/docs/current/wal-intro.html) | [InnoDB redo replay](https://dev.mysql.com/doc/refman/8.4/en/innodb-recovery.html) + doublewrite | Rollback journal / WAL replay |
| Recovery phase after crash | None (consistent by construction) | Replay WAL since last checkpoint | Replay redo, apply/rollback undo | Roll back journal / checkpoint WAL |
| Validation / repair | `gfix -validate`, online validation, `gfix -mend` | `amcheck`, `pg_amcheck` | `CHECK TABLE`, InnoDB force-recovery | [`PRAGMA integrity_check`](https://sqlite.org/pragma.html#pragma_integrity_check) |
| Backup while live | Yes (both tools) | Yes | Yes (hot backup tools) | Yes (backup API) |
| Continuity / DR | Shadow; replica (journal) | Streaming standby; PITR | Replica; Group Replication | Litestream / LiteFS |

## Discussion

**The presence or absence of a log defines the recovery story.** PostgreSQL and MySQL/InnoDB recover by *replaying* their write-ahead / redo logs to bring a possibly-inconsistent file forward to the last durable state — and that same log gives them **point-in-time recovery**: archive the log stream and you can restore to any moment. Firebird made the opposite choice (careful writes, no log — see the [on-disk structure](on-disk-structure.md#advantages-of-the-firebird-on-disk-structure)): its file is consistent at all times, so crash recovery is essentially *free and instant*, but it has no log to replay for PITR. This is the same trade-off that runs through the whole Firebird design, and it is exactly why the [replication journal was added in v4](replication-architecture.md#firebird-evolution-3--4--5--6--future) — when the project wanted a replayable change stream, it had to build one, because recovery didn't already produce one.

**Everyone offers logical + physical + incremental, but incremental is where they differ.** Firebird ships native multi-level physical incrementals in `nbackup`; PostgreSQL builds incrementals on WAL archiving; MySQL relies on XtraBackup/Enterprise Backup for physical/incremental; SQLite has only whole-file backup (its incremental story is external, via Litestream shipping the WAL — see the [replication comparison](replication-architecture.md#sqlite-replication-as-a-bolt-on)). The pattern mirrors the [embedded/serverless split](embedded-architecture-comparison.md): the servers bake rich backup tooling into the engine, SQLite keeps the engine tiny and pushes it outside.

**Firebird's gbak restore is quietly a maintenance tool.** Because a logical restore rebuilds every page and index from scratch, the gbak backup/restore cycle simultaneously backs up, defragments, reclaims dead-version space, and migrates ODS versions — a single operation doing what several separate ones do elsewhere (`pg_dump` + `REINDEX` + `VACUUM FULL`). It is slower than a physical copy, which is exactly why `nbackup` exists alongside it for large databases.

## Hands-on: samples, tests and debugging

### C++ sample — [`samples/cpp/backup.cpp`](samples/cpp/backup.cpp)

A complete gbak backup + restore round trip with **no gbak binary on the client**: the sample drives the [logical-backup path](#gbak-logical-backup) through the Services API — the same route `gbak -se` and `fbsvcmgr` take. It creates a scratch database with three rows, attaches to `service_mgr`, starts `isc_action_svc_backup` with `isc_spb_verbose` and streams gbak's log line by line via `isc_info_svc_line`, then starts `isc_action_svc_restore` (`isc_spb_res_replace`) the same way, and finally attaches to the restored database to prove the rows survived. The backup runs while the source attachment is still open — the "online, snapshot-consistent" property in action.

```sh
cmake -B build samples && cmake --build build
./build/backup        # default: inet://localhost//tmp/fbhandson/backup.fdb
```

Verified output (privilege lines trimmed):

```text
source ready: BR_ITEMS with 3 rows

== backup: /tmp/fbhandson/backup.fdb -> /tmp/fbhandson/backup.fbk ==
  gbak> gbak:readied database /tmp/fbhandson/backup.fdb for backup
  gbak> gbak:creating file /tmp/fbhandson/backup.fbk
  gbak> gbak:starting transaction
  gbak> gbak:use up to 1 parallel workers
  ...
  gbak> gbak:    writing table "PUBLIC"."BR_ITEMS"
  gbak> gbak:    writing data for table "PUBLIC"."BR_ITEMS"
  gbak> gbak:3 records written
  ...
  gbak> gbak:closing file, committing, and finishing. 3072 bytes written

== restore: /tmp/fbhandson/backup.fbk -> /tmp/fbhandson/backup_restored.fdb ==
  gbak> gbak:opened file /tmp/fbhandson/backup.fbk
  gbak> gbak:transportable backup -- data in XDR format
  gbak> gbak:created database /tmp/fbhandson/backup_restored.fdb, page_size 8192 bytes
  gbak> gbak:restoring data for table "PUBLIC"."BR_ITEMS"
  gbak> gbak:   3 records restored
  ...
  gbak> gbak:    activating and creating deferred index "PUBLIC"."RDB$PRIMARY1"
  gbak> gbak:adjusting the ONLINE and FORCED WRITES flags

restored database says: 3 rows, max name = gamma
done.
```

The restore log is the [rebuilding property](#gbak-logical-backup) made visible: fresh database, data loaded, *then* indexes built ("activating and creating deferred index").

### fb-cpp sample — [`samples/fb-cpp/backup.cpp`](samples/fb-cpp/backup.cpp)

The same round trip through [fb-cpp](https://github.com/asfernandes/fb-cpp) (vendored at [`extern/fb-cpp`](extern/fb-cpp)), the modern C++20 wrapper over the OO API, which has a class purpose-built for this task: `BackupManager`. The whole Services choreography of the OO-API version — the SPB_ATTACH and SPB_START blocks, `isc_action_svc_backup`/`isc_action_svc_restore`, the `isc_info_svc_line` drain loop — collapses into two option objects (`BackupOptions().setDatabase(...).setBackupFile(...)`, `RestoreOptions().setReplace(true)`) plus a `setVerboseOutput` callback that receives gbak's log one `std::string_view` line at a time; one `BackupManager` holds the one `service_mgr` attachment.

```sh
cmake -B build samples && cmake --build build   # needs libboost-dev + libboost-filesystem-dev
./build/fbcpp_backup
```

Verified: the same gbak log as the OO-API run — backup ends with `gbak:3 records written` and `closing file, committing, and finishing. 3072 bytes written`; the restore shows `backup version is 12`, `3 records restored`, indexes deferred until `activating and creating deferred index "PUBLIC"."RDB$PRIMARY1"` — and the final check prints `restored database says: 3 rows, max name = gamma`.

### JavaScript sample — [`samples/nodejs/backup.js`](samples/nodejs/backup.js)

The same round trip through node-firebird, which implements the Services API wire protocol (`op_service_attach`/`op_service_start`/`op_service_info`) in pure JavaScript: `Firebird.attach({ manager: true })` returns a `ServiceManager` whose `backupAsync`/`restoreAsync` build the same SPB blocks and hand back a Node `Readable` stream of gbak's verbose lines (`cd samples/nodejs && node backup.js`). Verified: identical gbak log, ending in `restored database says: 3 rows, max name = gamma`. One wire-level delta worth noticing: the driver's restore always sends a page-size tag (default 4096), so the sample passes `pagesize: 8192` explicitly — a reminder that a gbak restore *re-decides* physical parameters rather than copying them.

### Rust sample — [`samples/rust/src/bin/backup.rs`](samples/rust/src/bin/backup.rs)

The Rust version through [rsfbclient](https://github.com/fernandobatels/rsfbclient), Rust's Firebird client (`cd samples/rust && cargo run --bin backup`), runs the round trip through the crate's `services` module: `ServiceManager::builder()...attach()` attaches to `service_mgr` through libfbclient — native backend only; the pure-Rust wire implementation has no service opcodes, unlike node-firebird (which reimplements `op_service_attach` on the wire) — and offers exactly the two actions this document needs, `isc_action_svc_backup` and `_restore`, with the `isc_info_svc_line` loop the C++ sample writes out hidden behind a per-line closure. The sample prepares the source database in-driver (`SimpleTransaction` DDL and inserts building `BR_ITEMS`), calls `backup_with_output` and then `restore_with_output` with `SvcRestoreOptions { replace: true, .. }` — both paths server paths — and then reconnects in-driver to the restored copy to verify it. The backup runs while the source attachment is still open, demonstrating the online property the same way the other samples do.

Verified: the service manager answers `LI-T6.0.0.2182 Firebird 6.0 3e1aacb`, and the gbak log matches the other runs — `gbak:3 records written`, `closing file, committing, and finishing. 3072 bytes written` on backup; `backup version is 12`, `3 records restored` and `activating and creating deferred index "PUBLIC"."RDB$PRIMARY3"` on restore — and the in-driver check of `/tmp/fbhandson/backup_rust_restored.fdb` prints `restored database says: 3 rows, max name = gamma`.

### Free Pascal sample — [`samples/fpc/backup.pas`](samples/fpc/backup.pas)

The same round trip through [fbintf](https://github.com/MWASoftware/fbintf) (vendored at [`extern/fbintf`](extern/fbintf)), MWA Software's Firebird Pascal API — the layer under IBX (`make -C samples/fpc bin/backup && samples/fpc/bin/backup`) — and it reaches the Services API natively, like the C++ OO API, rsfbclient's native backend and node-firebird's pure-JS reimplementation — but with the request blocks in the open rather than behind two fixed actions. `FirebirdAPI.GetServiceManager('localhost', TCP, SPB)` returns an `IServiceManager`; the request block is built tag by typed tag (`Req.Add(isc_action_svc_backup)`, `Req.Add(isc_spb_dbname).AsString`, `isc_spb_verbose`), and gbak's verbose log is streamed by re-querying `isc_info_svc_line` until an empty line signals the service is done — the same drain loop serving both the backup and the `isc_spb_res_replace` restore. The backup runs while the source attachment is still open, the online property of the [gbak section](#gbak-logical-backup).

Verified: the backup ends with `gbak:3 records written` and `closing file, committing, and finishing. 3072 bytes written`; the restore reports `backup version is 12`, `3 records restored`, and defers the primary-key index until `activating and creating deferred index "PUBLIC"."RDB$PRIMARY4"`; the final in-driver check prints `restored database says: 3 rows, max name = gamma` — the same log and the same verdict as the C++, JavaScript and Rust runs.

### Python sample — [`samples/python/backup.py`](samples/python/backup.py)

The same round trip through [firebird-driver](https://github.com/FirebirdSQL/python3-driver), the FirebirdSQL project's own Python driver over libfbclient (`python3 samples/python/backup.py`), which wraps the Services API natively — at the fb-cpp `BackupManager` level of convenience: `connect_server()` is the `service_mgr` attachment, `srv.database.backup(database=..., backup=..., verbose=True)` and `srv.database.restore(..., flags=SrvRestoreFlag.REPLACE)` build the `isc_action_svc_backup`/`_restore` SPBs from keyword arguments, and `callback=` receives gbak's log one line at a time while the driver runs the `isc_info_svc_line` drain loop. Like node-firebird's page-size tag, the driver's restore always sends one physical parameter of its own: `isc_spb_res_access_mode` (read-write by default). One trap found while writing the sample is worth a paragraph of its own, because it is this document's [provider story](architecture-comparison.md) in miniature: `connect_server('localhost')` does **not** mean "the server on localhost" — its argument names a *registered server configuration*, an unknown name falls back to defaults with no host, and the driver attaches to plain `service_mgr`, i.e. the **embedded** engine's service manager inside the Python process. That gbak then tries to open the source database itself, while the server holds it, and fails with `I/O error during "lock" operation ... Database already opened with engine instance, incompatible with current`. The sample registers the host first (`driver_config.register_server(...)`, `host = 'localhost'`), which yields `localhost:service_mgr`, the server's own.

Verified: with the source attachment still open, the backup ends with `gbak:3 records written` and `closing file, committing, and finishing. 3072 bytes written`; the restore reports `backup version is 12`, `3 records restored`, and defers the primary key until `activating and creating deferred index "PUBLIC"."RDB$PRIMARY1"`; the final check of `/tmp/fbhandson/backup_py_restored.fdb` prints `restored database says: 3 rows, max name = gamma` — the same log and verdict as the other four runs.

### Go sample — [`samples/go/backup/main.go`](samples/go/backup/main.go)

The same round trip through [firebirdsql](https://github.com/nakagami/firebirdsql), a pure-Go wire-protocol driver behind `database/sql` (`cd samples/go && go run ./backup`). Of the wire-only drivers it sits with node-firebird, not rsfbclient's pure-Rust backend: it reimplements `op_service_attach`/`op_service_start`/`op_service_info` in Go, so neither a gbak binary nor `libfbclient` is involved. `firebirdsql.NewBackupManager` builds the `isc_action_svc_backup`/`_restore` SPBs from option structs (`NewBackupOptions()`, `NewRestoreOptions(WithReplace())`).

Two things differ from the other twins:

- **Each call opens its own service attachment.** Every `Backup` or `Restore` opens and closes its own `service_mgr` attachment, where the C++ twin reuses one for both actions.
- **gbak's log arrives on a Go channel.** The `isc_info_svc_line` drain feeds a channel that the *caller* owns. The operation runs in a goroutine and closes the channel when done, while the main goroutine ranges over the lines.

As in every twin, the backup runs while the source attachment is still open.

Verified (log trimmed; it matches the C++ run line for line): the backup ends with `gbak:3 records written` and `gbak:closing file, committing, and finishing. 3072 bytes written`. The restore reports `backup version is 12`, `created database /tmp/fbhandson/backup_go_restored.fdb, page_size 8192 bytes` and `3 records restored`, and it defers the primary key until `activating and creating deferred index "PUBLIC"."RDB$PRIMARY1"`. The final in-driver check prints `restored database says: 3 rows, max name = gamma`. The driver also ships an `NBackupManager` (`isc_action_svc_nbak`/`_nrest`/`_nfix`) for the [physical-backup path](#nbackup-physical-incremental-backup), which this round trip does not exercise.

### Java sample — [`samples/java/src/main/java/fbsamples/Backup.java`](samples/java/src/main/java/fbsamples/Backup.java)

The same round trip through [Jaybird](https://github.com/FirebirdSQL/jaybird), the FirebirdSQL JDBC driver (`cd samples/java && mvn -q compile exec:exec -Dsample=Backup`). Like the Go driver, Jaybird reimplements the Services API in Java, with no gbak binary and no `libfbclient`. `org.firebirdsql.management.FBBackupManager` builds the `isc_action_svc_backup`/`_restore` SPBs from setters (`setVerbose(true)`, `setRestoreReplace(true)`), runs the `isc_info_svc_line` drain loop itself, and writes gbak's log to the `OutputStream` passed to `setLogger()`, which the twin prefixes line by line. The step no other twin takes is `FBStreamingBackupManager`. It starts the same service with the backup file set to `stdout`, so the `.fbk` is sent over the service connection *into the JVM* (into a `byte[]` here, in practice a local file or a socket), and a restore streams it back again. The server never writes a backup file of its own, which matters when the database host has no room or no access for one. Jaybird notes that streaming backups cannot also produce verbose output.

Verified (log trimmed; it matches the C++ run line for line): with the source attachment still open, the backup ends with `gbak:3 records written` and `gbak:closing file, committing, and finishing. 3072 bytes written`. The restore reports `backup version is 12`, `created database /tmp/fbhandson/backup_java_restored.fdb, page_size 8192 bytes` and `3 records restored`, and it defers the primary key until `activating and creating deferred index "PUBLIC"."RDB$PRIMARY1"`. The check prints `restored database says: 3 rows, max name = gamma`. The streaming leg reports `received 3072 bytes of backup into a Java byte[]`, the same size as the server-side file, and `restored from the stream, /tmp/fbhandson/backup_java_streamed.fdb says: 3 rows, max name = gamma`.

### C# sample — [`samples/csharp/Samples/Backup.cs`](samples/csharp/Samples/Backup.cs)

The same round trip through [FirebirdClient](https://github.com/FirebirdSQL/NETProvider), the FirebirdSQL ADO.NET provider (`cd samples/csharp && dotnet run -- Backup`). Its managed client speaks the Services API itself, with no gbak binary and no `libfbclient`. `FirebirdSql.Data.Services.FbBackup` and `FbRestore` build the SPB from properties (`Verbose = true`, `Options = FbRestoreFlags.Create | FbRestoreFlags.Replace`, a `BackupFiles` list), run the `isc_info_svc_line` drain loop, and raise one `ServiceOutput` event per line of gbak's log. Like Jaybird, the provider also has the streaming pair. `FbStreamingBackup` writes the `.fbk` to any `System.IO.Stream` you give it as `OutputStream` (a `MemoryStream` here; a `FileStream`, a `GZipStream` or a socket work the same way), and `FbStreamingRestore` reads it back from `InputStream`, so the server never writes a backup file. Unlike Jaybird's streaming manager, the streaming *restore* accepts `Verbose = true` and emits its log over the same service connection (62 lines here).

Verified (log trimmed; it matches the C++ run line for line): with the source attachment still open, the backup ends with `gbak:3 records written` and `gbak:closing file, committing, and finishing. 3072 bytes written`. The restore reports `backup version is 12`, `created database /tmp/fbhandson/backup_cs_restored.fdb, page_size 8192 bytes` and `3 records restored`, and it defers the primary key until `activating and creating deferred index "PUBLIC"."RDB$PRIMARY1"`. The check prints `restored database says: 3 rows, max name = gamma`. The streaming leg reports `received 3072 bytes of backup into a .NET MemoryStream`, the same size as the server-side file, and `restored from the stream (62 verbose lines), /tmp/fbhandson/backup_cs_streamed.fdb says: 3 rows, max name = gamma`.

### Things to try

- Add `start->insertTag(&st, isc_spb_bkp_metadata_only)` (C++) or `metadataonly: true` (JS) and compare the `.fbk` sizes and the restore log — structure without data, the `-SKIP_DATA` idea from the [gbak section](#gbak-logical-backup).
- Insert 100k rows before backing up, then time backup vs restore: the restore's index-rebuild phase dominates, which is why it doubles as defragmentation.
- Do the physical counterpart at the console: `nbackup -b 0` then `-b 1` on the scratch database and compare file sizes with the ~2.5 MB / ~131 KB result [above](#nbackup-physical-incremental-backup) (remember `nbackup -r`'s target must not exist).
- Pull the backup *to the client* instead: replace the server-side `.fbk` path with `stdout` handling (`isc_spb_bkp_file = "stdout"` + `isc_info_svc_to_eof`) — the mechanism behind remote backups without server file access.

### Debugging this in C++ (gdb)

With a [debug build of the engine](debugging-firebird.md), the whole service-driven backup is steppable in one process, because for Super the service *runs inside the server* (and under the embedded engine, inside your own process):

```gdb
break Service::start            # src/jrd/svc.cpp:1969 — the SPB action block arriving from the client
break gbak                      # src/burp/burp.cpp:558 — gbak's entry point when run as a service thread
break BACKUP_backup             # src/burp/backup.epp:213 — the logical dump (per-table data walk)
break RESTORE_restore           # src/burp/restore.epp:339 — the rebuild: create DB, load, then indexes
break BackupManager::beginBackup  # src/jrd/nbak.cpp:240 — nbackup's stall: writes diverted to the delta
break CCH_flush                 # src/jrd/cch.cpp:1192 — careful-write ordering (crash-recovery basis)
```

`Service::start` shows the exact bytes the samples built (`isc_action_svc_backup`, dbname, bkp_file, verbose) being parsed and a thread spawned around `gbak()` — backtraces from `BACKUP_backup` reveal gbak is just another client running inside the server, reading through a snapshot transaction. `BackupManager::beginBackup` is the `ALTER DATABASE BEGIN BACKUP` stall from the [nbackup section](#nbackup-physical-incremental-backup) (watch `backup_state` change), and `check_precedence` (`src/jrd/cch.cpp:3177`), reached from `CCH_flush`, is the page-ordering machinery that makes ["recovery" a no-op](#crash-recovery-consistency-without-a-log): the reason there is no log to replay is decided here, one page-write dependency at a time.

## A restore is a conversation the client leads

It is tempting to read `gbak -c` as "the backup tool writes a database".
It does not. gbak writes a **catalog**, one row at a time, through the
same request API any client could use, and asks the server to make each
row into an object. Watching a restore from the server's side of the wire
makes the division of labour precise, and several of its rules are not
what the shape of the data would suggest.

**The client leaves the server's numbers blank.** A `STORE X IN
RDB$RELATIONS` arrives with `RDB$RELATION_ID` and `RDB$FORMAT` NULL; the
engine assigns the id in a *before-insert* trigger and asserts the client
did not supply one (`SystemTriggers::beforeInsertRelation`). The column
rows follow the relation's own row, so the relation's format cannot be
laid out when the row is stored — it is computed at commit, from the
catalog as it then stands. A server that fills the id in *after* the row
is written re-keys nothing, and the engine's second lookup probe — by id,
through `RDB$INDEX_1` — then misses a relation whose every column reads
correctly.

**An index is stored disabled, on purpose.** Every index gbak restores
carries `RDB$INDEX_INACTIVE = 3` (`DEFERRED_ACTIVE`), a primary key
included; the coercion at `restore.epp:6843` turns an active index into
a deferred one unconditionally. Storing the row posts the engine no work
at all — `indexDfw` returns without posting when the index id is null.
The b-tree is built much later, when the restore's tail modifies that 3
back to 0 after the data is loaded, and `afterUpdateIndex` catches the
transition. A primary key is not visible on the index's row at all; only
`RDB$RELATION_CONSTRAINTS` says so.

**The data goes through the batch API — if the client can find out that
it may.** gbak takes the negotiated protocol version not from any
protocol field but by scanning the server's *version string* for `")/P"`
(`restore.epp:857`), and falls back to hand-built BLR store requests when
it finds none. Then it asks the batch for its parameters and, having sent
`TAG_BUFFER_BYTES_SIZE = 0` meaning *"as much as you have"*
(`DsqlBatch.cpp:117` lifts a zero to the hard limit), refuses through its
own client library a server that answers that zero back
(`client/interface.cpp:3195`). Neither rule is written anywhere a
protocol reader would look.

**The tail realigns the name counters, and it matters.** After the data,
gbak runs nine `EXECUTE BLOCK`s of one shape:

```sql
EXECUTE BLOCK AS
  DECLARE VARIABLE maxInTable INT; DECLARE VARIABLE currentGen INT;
BEGIN
  SELECT FIRST(1) CAST(SUBSTRING(RDB$INDEX_NAME FROM 5 FOR 32) AS INT)
    FROM RDB$INDICES
   WHERE SUBSTRING(RDB$INDEX_NAME FROM 5 FOR 32) SIMILAR TO '[0-9]+ *'
     AND RDB$INDEX_NAME STARTING WITH 'RDB$'
   ORDER BY 1 DESC INTO :maxInTable;
  currentGen = gen_id(RDB$INDEX_NAME, 0);
  IF (currentGen < maxInTable) THEN
    EXECUTE STATEMENT 'SET GENERATOR SYSTEM.RDB$INDEX_NAME TO ' || maxInTable;
END
```

one per system generator (`genToFix[]`, `restore.epp:12432`). A server
that stores the catalog rows itself leaves those counters at zero, and
without this step its next `CREATE TABLE` would mint `RDB$1` and
`RDB$PRIMARY1` a second time. The blocks exercise, in one statement,
several corners a server can pass every other test without: a
mixed-case declared variable (a bare identifier, and so folded), `FIRST
(1)` with parentheses, a zero-step `gen_id` that reads without drawing,
a schema-qualified `SET GENERATOR`, and a `SET` statement reaching the
server as a dynamic *immediate* statement rather than a query.

**The closing message names the consequence, not the cause.** gbak's
`flag_on_line` is initialised true and only ever cleared; when it is
clear at the end, the message is *"Database is not online due to failure
to activate one or more indices"* — whatever cleared it. A restore whose
indices activated perfectly and whose counter blocks failed prints
exactly that. The nine errors sat in the log directly under *"adjusting
system generators"*, and the way to find them was to read the step whose
messages preceded them, not the verdict.

**A real database, not a fixture.** The fixture that closed the last
section had two domains and one table. The `employee` sample that ships
with Firebird has 83 domains with defaults and CHECK clauses, eleven
tables, a view, twenty-two procedures, four user triggers, five
exceptions, two generators, fourteen foreign keys, sixty-eight check
constraints, two array columns and every row - and restoring it through
a server that only answers requests is the test of whether the
conversation above was understood or merely transcribed. What the
restore asks for after the tables is, in gbak's order: a blob column in
a legacy message arrives as an *id* the client created with
`op_create_blob2` a moment earlier, and it is the store's assignment -
`blb::move`, run from `EXE_assignment` before the record is written -
that materialises the temporary blob into the target relation, with the
target column's sub-type and character set winning over whatever the
client declared. An array column arrives through the slice API:
`op_put_slice` with an SDL program naming the field and its bounds, the
elements in XDR form - and a `VARCHAR` element travels in the
*cstring* form, because `SDL_info` types `blr_varying2` as
`dtype_cstring` with a length of `sizeof(USHORT)` plus the declared
width, landing in a seventeen-byte `vary` slot. A generator's id is
assigned at *store* time, not at commit (`set_metadata_id` in
`VIO_store`, drawing from the master generator), and its value is set by
a request of gbak's own making: a declared `INT64` variable assigned
`gen_id3(<generator>, <value>)` - a draw over the zeroed slot, not a
`SET GENERATOR`. Exceptions, procedures and functions take their numbers
the same way from the system generators named for them. A batch only
translates `SQL_BLOB` parameters through its blob map; an array is
`SQL_QUAD` and its temporary id passes to the request untouched, which
is why gbak never registers one.

Two of the walls were about *time*, and both are visible only in a real
database. gbak stores a domain's `RDB$COMPUTED_BLR` and
`RDB$VALIDATION_BLR` last of all, by a `MODIFY` of the `RDB$FIELDS` row
after every table's data is in (`update_global_field`), because the BLR
names relations that did not exist when the domain was stored. By then
each table using the domain has had its format and runtime summary built
without them; the engine's `dfw modify_field` re-versions every dependent
table, and that is the whole reason the engine's own restore of
`employee` leaves its three computed-column tables at `RDB$FORMAT` 2.
And triggers arrive after the table *and its data*, while the engine
loads a table's triggers from the `RSR_trigger_name` entries of its
runtime summary - so a summary built at the table's own commit describes
a table whose triggers never fire, and it has to be rebuilt when the
trigger row commits. The order in that summary is not decoration: the
engine writes user triggers first and constraint triggers second, each
sorted by position (`DdlNodes.epp:9190-9250`), and that is the order
same-position triggers fire in. On `EMPLOYEE`, `SET_EMP_NO` runs before
`CHECK_3`, so a row that fails its check has already drawn the
generator; a server that listed them alphabetically read 147 where the
engine reads 148.

That last number is the point of method. The restored file was checked
three ways that all passed while it was still wrong: the catalog rows
diffed clean against the engine's restore, `gfix -v -full` found nothing,
and every `SELECT` answered. What found the remaining defects was
handing the file to the real engine and *writing* to it - inserting a
row whose key a trigger assigns, one that fails a domain validation, two
that fail check constraints, updating a salary the history trigger
records - and comparing not just the outcomes but the generator values
afterwards. With those fixed, `isql -x` extracts identical DDL from the
two restores, and the reads and writes agree. Three catalog-only
differences remain for the next chunk: `RDB$DEPENDENCIES`, which the
engine builds by compiling the BLR at commit; the `SQL$` security classes
`dfw_grant` computes from the restored privileges; and a view's
`RDB$DBKEY_LENGTH`, where gbak's own adjustment pass wrote 16 through one
server and the engine ends at 0.

**The third half of "readable".** The three checks that passed while the
restored file was still wrong - the catalog diff, `gfix`, `SELECT` - had a
fourth blind spot that none of the write probes touched either, because
every probe ran as SYSDBA. gbak's backup carries the *names* of security
classes on the object rows and no class rows at all; the engine
recompiles every class from the restored privileges at commit
(`dfw_grant`, `GRANT_privileges`), draws a class for an object that
arrived without one, and gives each table a default class. A server that
stored the rows and stopped there left objects naming classes that did
not exist - and the engine treats a class with no row as *unchecked*.
Measured with an ordinary user: on the engine's restore,
`gen_id(EMP_NO_GEN, 0)` is refused with *no permission for USAGE access*;
on the row-only restore the same user read the generator. The restored
database was more permissive than the one backed up, and nothing SYSDBA
could run would have shown it. The same commit-time shape closes the
last of the engine's derived catalog: `RDB$DEPENDENCIES`, which gbak does
not back up and the engine rebuilds by compiling each object's BLR with
dependency collection on. Walking the stored BLR with the operand grammar
of the engine's own pretty-printer, and emitting exactly the references
its parser records - a stream, a field of a bound context (a trigger's
contexts 0 and 1 being its own table, which is why a trigger's columns
yield field rows and no relation row), a call, a generator, an exception,
a domain named in a descriptor - reproduces the engine's rows column for
column, and with them the engine's refusals to drop what something still
uses.

### Using the restored database through the conversion

A restore that leaves the engine's own file is half the test; the other
half is whether the conversion can serve that file. Reading every sample
table, the arrays, the views, the union of counts and the context
variables through fire-crab, and writing through the sample's own CHECK
constraints and triggers, now answers what the engine answers over its own
restore, with two exceptions worth recording. The first is the procedure
`DEPT_BUDGET`, whose body uses a singleton `SELECT INTO`, an aggregate into
a variable, a cursor loop with scaled arithmetic, and recursion through
`EXECUTE PROCEDURE ... RETURNING_VALUES`. Closing it turned out to say
more about the engine than about PSQL. The sample's bodies never reached
the conversion's source interpreter at all: a restored procedure carries
the engine's compiled BLR, and the conversion runs that first. What kept
the ten procedures from answering were four narrow things, each measured
on the engine before it was written: the paren-less call spelling
`EXECUTE PROCEDURE dept_budget :rdno`, a SUM and AVG that folded only
integers and so answered NULL over a DECIMAL column, a COMPUTED BY column
read as an empty record slot instead of its stored expression, and a FOR
SELECT whose source is another procedure called with arguments. One more
law came out of the measurements: `EXECUTE PROCEDURE` receives exactly one
output message and then unwinds the request, so whatever a body does after
its first SUSPEND never happens, while `SELECT * FROM p` runs the body to
its end. A conversion that ran every body to the end and took the first
row answered the same values but performed side effects the engine never
would. All ten procedures now run identically, exceptions, line numbers
and rollbacks included.

The last step turns the question around. Instead of restoring the sample,
the conversion now builds it from the same two scripts Firebird ships to
build it, `empddl.sql` and `empdml.sql`, into an empty database the engine
created. The first attempt refused fifty-one of the DDL statements; the
finished run refuses none, and the engine, reading both files afterwards,
extracts the same DDL from each and finds the same generated names in the
same order: the constraint numbers, the shared index counter that names a
primary key `RDB$PRIMARY5` and the next foreign key `RDB$FOREIGN6`, the
check-trigger pairs, the security classes, the dependency rows, the
privileges, and every row of data. Getting there was mostly a matter of
measuring what the engine stores for constructs the conversion had refused
or approximated: a text `IN` list casts each member to the tested column's
type, a comma-separated FROM is one flat record selection with the WHERE as
its boolean, an array element is `blr_index` over the field with a count
and the subscripts, a selectable procedure used as a source is
`blr_procedure` with its arguments, a concatenation of two VARCHAR domains
is a VARCHAR of their summed lengths with no precision, and a stored body
keeps its comments. One lesson was about tooling rather than the engine:
the line numbers isql reports for a failing statement in a script do not
name the statement, and two rounds of diagnosis went astray before the
server's own trace of what it refused became the source of truth.

The second exception is the engine's. Deleting department 600, which two
employees and two sub-departments reference, is refused by the shipped
`employee.fdb` and by fire-crab, but allowed by the engine over its own
freshly restored copy. The catalogue is identical in both files; what
differs is the order of the rows the partner lookup walks, and the engine
at this snapshot checks only the first partner of a parent index on
`DELETE` and on a key `UPDATE`. A fresh database with three child tables
referencing one parent reproduces it without a backup involved: the engine
refuses the delete of the row the first child references and allows the
other two, while the conversion, restored from that database's backup,
refuses all of them. A restore does not corrupt the constraint, but by
rewriting the catalogue in a different order it changes which single
partner the engine happens to enforce - which is why a differential
harness must compare against the shipped file as well as the restored one.

### The backup the conversion writes

The other direction of the same conversation is a backup written by the
conversion and restored by the shipped `gbak`. The test that settles it is
not a comparison of the two backup files - relation order in a backup is
the physical order of the catalogue rows, and the header carries a
timestamp - but of what the real restore makes of each. The engine and the
conversion each back up the same employee file, the engine restores both,
and the two restored databases must be one database: the extracted DDL,
the generated names and identifiers, the security classes and owners, the
dependencies, every privilege row, every data row and every array. Measured
on the employee database built from its own scripts and on the restored
sample, they are, down to the path in the `CREATE DATABASE` comment.

Most of what had to change was learned by laying the engine's stream next
to the conversion's, record by record. Two attributes of a field record,
its sub-type and its scale, had been transposed for as long as the writer
existed, so every `NUMERIC` column had come back from a restore as a plain
64-bit integer. Columns had been matched to their descriptors by position,
which holds for a table the conversion created and fails for one the
engine's restore created. An array slice in the stream opens with its own
raw length before the first element, and without that word the restore
read a character count from the wrong place. And the engine stamps an owner
on every field record, a security class on every named domain, exception
and relation, and no object-schema on a privilege granted on a schema
itself; the conversion wrote none of these, and the restore, finding
objects without owners or classes, invented what was missing - twenty
`USAGE` grants to `PUBLIC` in one restore and none in the other, default
security classes handed out in arrival order, and two schema grants that
silently disappeared. None of this was an error the restore reported. It
was visible only because the same file had been backed up twice and the two
restores were held against each other.

### The restore the conversion performs

The conversion can also be the one that restores. Given the engine's own
backup of the employee database, the conversion's service restores it, and
the test is whether the result is the database the engine's own restore
produces from the same file. Opened side by side, the two agree: the
schema, the generated constraint and index names as the file carried them,
the relation identifiers, the security classes and the order in which they
are numbered, the dependencies, the privilege rows, and every stored row
read by name, its blobs and arrays included.

The privileges are the part that had been missing. A backup carries the
access rows as they stood, and the conversion had been parsing them and
throwing them away, on the reasoning that grants are metadata rather than
data. But a restored object without its access rows is not a restricted
object; to the engine it is an unchecked one, and a query the original
database would have refused now succeeds. So the restore stores the rows as
the file gives them and recomputes each object's access list from its
owner, exactly as a fresh grant would. One difference is left standing and
recorded rather than hidden: the engine assigns each column an internal
identifier in the order the backup lists the fields and lays the physical
record out to match, while the conversion assigns them in the order of the
identifiers themselves. On a table whose stored column order differs from
its identifier order the two catalogues disagree in that one column, and a
bare "select star" lists such a table's columns in the identifier order.
Every column read by name, and every other catalogue row, is identical.

## Further research

**Firebird**

- [`doc/README.gbak`](https://github.com/FirebirdSQL/firebird/blob/master/doc/README.gbak) — gbak enhancements (selective, parallel).
- [`doc/README.online_validation`](https://github.com/FirebirdSQL/firebird/blob/master/doc/README.online_validation) — online validation without exclusive access.
- The [on-disk-structure document](on-disk-structure.md) for the careful-write / no-WAL recovery basis and the SCN used by `nbackup`, and the [replication document](replication-architecture.md) for the journal/replica DR path.

**PostgreSQL**

- [Backup and restore](https://www.postgresql.org/docs/current/backup.html), [SQL dump](https://www.postgresql.org/docs/current/backup-dump.html), [Continuous archiving and PITR](https://www.postgresql.org/docs/current/continuous-archiving.html), [`pg_basebackup`](https://www.postgresql.org/docs/current/app-pgbasebackup.html), [WAL](https://www.postgresql.org/docs/current/wal-intro.html).

**MySQL**

- [Backup and recovery methods](https://dev.mysql.com/doc/refman/8.4/en/backup-methods.html), [`mysqldump`](https://dev.mysql.com/doc/refman/8.4/en/mysqldump.html), [Point-in-time recovery via binlog](https://dev.mysql.com/doc/refman/8.4/en/point-in-time-recovery-binlog.html), [InnoDB recovery](https://dev.mysql.com/doc/refman/8.4/en/innodb-recovery.html); [Percona XtraBackup](https://docs.percona.com/percona-xtrabackup/8.0/), [MariaDB Backup](https://mariadb.com/kb/en/mariadb-backup/).

**SQLite**

- [Backup API](https://sqlite.org/backup.html), [`VACUUM` / `VACUUM INTO`](https://sqlite.org/lang_vacuum.html), [`PRAGMA integrity_check`](https://sqlite.org/pragma.html#pragma_integrity_check), [How to corrupt a database](https://sqlite.org/howtocorrupt.html).
