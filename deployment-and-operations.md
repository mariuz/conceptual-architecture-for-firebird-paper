# Deployment and Operations

Running a database in production is a different discipline from designing one: how it is packaged and installed, how it is configured, which execution model it runs, and how it is supervised. This document describes Firebird 6 deployment and operations — the install layout, the configuration files, `ServerMode`, aliases and per-database settings, and containerization — grounded in the actual files on a live server, then compares the operational model with PostgreSQL, MySQL and SQLite.

It is the operational bookend to the [high-availability](high-availability.md), [backup-and-recovery](backup-and-recovery.md), [monitoring-and-tuning](monitoring-and-tuning.md) and [connection-pooling](connection-pooling.md) documents, and it draws on the [main paper's `ServerMode` discussion](README.md#firebird-3-2016-unified-server-providers-and-plugins) and the [security document](security-architecture.md) (the access-control settings).

**Table of Contents**

* [What "deployment" means for each engine](#what-deployment-means-for-each-engine)
* [The Firebird install layout](#the-firebird-install-layout)
* [The configuration files](#the-configuration-files)
* [ServerMode: three execution models](#servermode-three-execution-models)
* [Aliases and per-database configuration](#aliases-and-per-database-configuration)
* [Service supervision and containers](#service-supervision-and-containers)
* [Comparison: PostgreSQL, MySQL, SQLite](#comparison-postgresql-mysql-sqlite)
* [Discussion](#discussion)
* [Further research](#further-research)

## What "deployment" means for each engine

The word means something fundamentally different depending on the engine's architecture — the same [embedded-vs-server divide](embedded-architecture-comparison.md) that runs through the series:

- For **Firebird, PostgreSQL and MySQL** (servers), deployment is: install packages, edit config files, choose an execution model, provision a data directory, and run and supervise a service on a port.
- For **SQLite** (a library), there is *no deployment* in this sense — no install of a server, no config files, no port, no service. "Operations" is file management: where the `.fdb`… the `.sqlite` file lives, how it is backed up, and which journal mode it uses. Firebird's own [embedded mode](embedded-architecture-comparison.md) sits here too — ship the client library, no server to run.

The rest of this document is about the server case; SQLite appears in the comparison as the deliberate absence of most of it.

## The Firebird install layout

A Firebird installation (verified on a live `/opt/firebird`) is a self-contained tree:

```mermaid
flowchart TB
    ROOT["$FIREBIRD (e.g. /opt/firebird)"]
    ROOT --> BIN["bin/  — isql, gbak, gfix, gstat, nbackup,<br/>fbsvcmgr, fbtracemgr, firebird, fbguard"]
    ROOT --> LIB["lib/  — libfbclient.so (client + embedded engine)"]
    ROOT --> PLUG["plugins/  — Engine14, Srp, ChaCha, udr_engine, ..."]
    ROOT --> INTL["intl/  — ICU + charset/collation modules"]
    ROOT --> TZ["tzdata/  — IANA time zones"]
    ROOT --> CONF["*.conf  — firebird / databases / plugins /<br/>replication / fbtrace"]
    ROOT --> SEC["security6.fdb  — the security database"]
```

_Figure 1: The Firebird install tree — binaries, the client/embedded library, plugins, INTL/tzdata, the config files, and the security database_

The whole engine, its [plugins](extensibility.md), the [INTL subsystem](internationalization.md), time-zone data and the [security database](security-architecture.md) live under one root. `libfbclient.so` is both the network client and the embedded engine ([embedded comparison](embedded-architecture-comparison.md)). Distributions ship this as `.deb`/`.rpm` packages, a Linux tarball, or a Windows installer; the default network port is **3050**.

## The configuration files

Firebird's behaviour is governed by a small set of text files at the install root, each with a clear scope:

| File | Scope | Governs |
|---|---|---|
| **`firebird.conf`** | Global (whole server) | `ServerMode`, port, cache, auth, wire crypt, providers, temp dirs, parallelism, access policy |
| **`databases.conf`** | Per database (and aliases) | Database aliases, and per-database overrides of most `firebird.conf` settings |
| **`plugins.conf`** | Plugins | Which plugin modules exist and their config (see [extensibility](extensibility.md)) |
| **`replication.conf`** | Replication | Journal/replica settings (see [replication](replication-architecture.md)) |
| **`fbtrace.conf`** | Trace/audit | System audit session config (see [monitoring](monitoring-and-tuning.md)) |

`firebird.conf` is the master switchboard. Settings that matter operationally (with their defaults, from the live file and `config.h`): `ServerMode = Super`, `RemoteServicePort = 3050`, `DefaultDbCachePages`, `AuthServer = Srp256`, `WireCrypt`, `Providers = Remote,Engine14,Loopback`, `TempDirectories`, `MaxParallelWorkers`, and the **`DatabaseAccess`** policy (`Full` / `None` / `Restrict <paths>`) that controls which filesystem locations may be opened as databases — a key hardening lever. Most settings can be overridden per database in `databases.conf`.

## ServerMode: three execution models

Firebird's most consequential deployment choice is `ServerMode`, which selects how the engine handles concurrency and caching (see the [main paper](README.md#firebird-3-2016-unified-server-providers-and-plugins) and [transactions document](transactions-and-concurrency.md)):

```mermaid
flowchart TB
    subgraph SUPER["Super (default)"]
        S1["one process, many threads"]
        S2["SHARED page cache"]
        S3["cheap connections, true SMP<br/>within a database"]
    end
    subgraph SC["SuperClassic"]
        SC1["one process, many threads"]
        SC2["PRIVATE page cache per attachment"]
    end
    subgraph CLASSIC["Classic"]
        C1["one PROCESS per connection"]
        C2["private cache; strongest isolation"]
        C3["heavier connections"]
    end
```

_Figure 2: The three `ServerMode` models — Super (threads + shared cache), SuperClassic (threads + private caches), Classic (process per connection)_

- **Super** (default) — a single multi-threaded process with **one shared page cache**. Connections are cheap (a thread), and multiple CPUs are used within a single database. Best general-purpose choice, and why Firebird rarely needs an [inbound connection pooler](connection-pooling.md#firebirds-inbound-connection-story).
- **SuperClassic** — multi-threaded, but each attachment has its **own** page cache.
- **Classic** — a **separate process per connection**, maximum isolation (a crash in one connection can't take others down) at the cost of heavier connections — closer to PostgreSQL's model.

Since Firebird 3 all three come from the *same binary*; switching is a configuration change (the shipped `changeServerMode.sh` helper flips it and restarts). This is unusual — most databases have one fixed process model; Firebird lets you pick per deployment.

## Aliases and per-database configuration

`databases.conf` decouples the *name* a client connects to from the *file* on disk, and attaches per-database settings. From the live file:

```
employee = $(dir_sampleDb)/employee.fdb          # alias → path
security.db = $(dir_secDb)/security6.fdb
{
    RemoteAccess = false                          # per-database overrides
    DefaultDbCachePages = 256
}
```

So a client connects to `inet://host/employee` (an alias) rather than exposing the filesystem path, and each database can carry its own cache size, access policy, replication settings, and more — overriding the global `firebird.conf`. The `$(dir_*)` macros keep paths relocatable. Aliases are also a **security** measure: with `DatabaseAccess = Restrict` plus aliases, clients can reach only the databases you name, never arbitrary files.

## Service supervision and containers

On the live host Firebird runs as a **systemd service** (`firebird.service`, verified active). Under it, **`fbguard`** is the guardian process that launches and, if it dies, **respawns** the `firebird` server — the built-in supervision that keeps the server up. On Windows it runs as a Windows service.

For containers, Firebird publishes an **official Docker image** ([`firebirdsql/firebird`](https://hub.docker.com/r/firebirdsql/firebird), built from [`firebird-docker`](https://github.com/FirebirdSQL/firebird-docker)): environment variables set the SYSDBA password, create a database, and select `ServerMode`, with the database directory mounted as a volume for persistence. This is the modern deployment path — an immutable image plus a mounted data volume, the same pattern as the other server databases.

## Comparison: PostgreSQL, MySQL, SQLite

| Aspect | **Firebird** | **PostgreSQL** | **MySQL** | **SQLite** |
|---|---|---|---|---|
| Deployment unit | Server install + `.fdb` files | Server + data cluster | Server + data dir | **A file (+ linked library)** |
| Primary config | `firebird.conf` | [`postgresql.conf`](https://www.postgresql.org/docs/current/runtime-config.html) | [`my.cnf`](https://dev.mysql.com/doc/refman/8.4/en/option-files.html) | **None** (PRAGMAs at runtime) |
| Access/auth config | `databases.conf`, `DatabaseAccess` | [`pg_hba.conf`](https://www.postgresql.org/docs/current/auth-pg-hba-conf.html) / `pg_ident.conf` | user table / config | Filesystem permissions |
| Data initialization | `create database` / `gbak` restore | [`initdb`](https://www.postgresql.org/docs/current/creating-cluster.html) (create cluster) | `mysqld --initialize` | Created on first open |
| One instance holds | Many databases (files) | Many databases (one cluster) | Many databases | **One** database (the file) |
| Execution model | **Configurable** (`ServerMode`) | Process per connection (fixed) | Thread per connection (fixed) | In-process (no server) |
| Name → storage | **Aliases** (`databases.conf`) | Database name in cluster | Database name | File path |
| Default port | 3050 | 5432 | 3306 | none |
| Supervision | systemd + `fbguard` | systemd / pg_ctl | systemd / mysqld_safe | none |
| Official container | [`firebirdsql/firebird`](https://hub.docker.com/r/firebirdsql/firebird) | [`postgres`](https://hub.docker.com/_/postgres) | [`mysql`](https://hub.docker.com/_/mysql) | none (bundle the lib) |
| Hardening surface | `DatabaseAccess`, aliases, WireCrypt | `pg_hba.conf`, TLS, `listen_addresses` | bind-address, TLS, users | file permissions |

## Discussion

**Firebird's operational signatures are the configurable `ServerMode` and the alias layer.** No other server here lets you choose the process/threading model as a *deployment setting* from one binary — PostgreSQL is always process-per-connection, MySQL always thread-per-connection. That flexibility lets one Firebird package serve an embedded-like single-user deployment, a shared-cache OLTP server, or a process-isolated Classic setup, tuned to the workload. The `databases.conf` **alias** layer is the other distinctive touch: clients connect to logical names, not paths, and per-database overrides plus `DatabaseAccess = Restrict` give a clean, file-oriented security and configuration boundary that PostgreSQL and MySQL express differently (through `pg_hba.conf` rules and the cluster/data-dir model).

**The config-file philosophies rhyme but differ in structure.** All three servers centre on a master config file (`firebird.conf` ≈ `postgresql.conf` ≈ `my.cnf`) plus auxiliary files. PostgreSQL notably splits *authentication and host-based access* into a dedicated `pg_hba.conf` — a powerful, rule-based client-authentication matrix that Firebird handles through `AuthServer`/`databases.conf`/`DatabaseAccess` and MySQL through its user table. The structural difference reflects lineage, not capability; each can express host restrictions, auth-method selection and TLS requirements, just organized differently.

**Containers have converged the deployment story — except for SQLite, which never needed it.** Firebird, PostgreSQL and MySQL all ship official images following the same idiom (immutable image + mounted data volume + env-var bootstrap), so operationally they now look alike from the outside: a container, a volume, a port, some environment variables. SQLite stands apart by design — there is nothing to deploy, supervise, or expose; you ship a file and a library and the "database server" is your own process ([embedded comparison](embedded-architecture-comparison.md)). The whole series' recurring split — invest in server machinery, or deliberately do without it — is nowhere more visible than in what it takes to *run* each of these.

## Hands-on: samples, tests and debugging

### C++ sample — [`samples/cpp/deployment.cpp`](samples/cpp/deployment.cpp)

Everything this document describes from the server's shell — [config files](#the-configuration-files), [`ServerMode`](#servermode-three-execution-models), the install tree — the engine also publishes back to any SQL client, and the sample reads that self-portrait three layers deep: **`MON$DATABASE`** for the physical facts of the attached database (file path, ODS, page size, sweep interval, forced writes), the **`RDB$CONFIG`** virtual table for the *effective* configuration — `firebird.conf` merged with any `databases.conf` overrides, with `RDB$CONFIG_IS_SET` distinguishing defaults from explicit settings — and the **`SYSTEM` context namespace** for engine version and session facts. Read-only, so it runs against the shared `employee` database.

```sh
cmake -B build samples && cmake --build build
./build/deployment        # default: inet://localhost/employee
```

Verified output:

```text
== MON$DATABASE: the database as deployed ==
  database file          /opt/firebird/examples/empbuild/employee.fdb
  ODS version            14.0
  page size              8192
  page buffers           2048
  sweep interval         20000
  forced writes          1
  SQL dialect            3
  crypt state            0

== RDB$CONFIG: effective configuration (selected of 69 settings) ==
RDB$CONFIG_NAME     RDB$CONFIG_VALUE            RDB$CONFIG_IS_SET
------------------- --------------------------- -----------------
DatabaseAccess      Full                        FALSE
DefaultDbCachePages 2048                        FALSE
MaxParallelWorkers  1                           FALSE
SecurityDatabase    /opt/firebird/security6.fdb FALSE
ServerMode          Super                       FALSE
WireCrypt           <null>                      FALSE

== settings explicitly set in config files ==
RDB$CONFIG_NAME RDB$CONFIG_VALUE RDB$CONFIG_SOURCE
--------------- ---------------- -----------------

== SYSTEM context: this engine, this session ==
  ENGINE_VERSION         6.0.0
  DB_NAME                /opt/firebird/examples/empbuild/employee.fdb
  NETWORK_PROTOCOL       TCPv4
  WIRE_CRYPT_PLUGIN      ChaCha64
  CLIENT_ADDRESS         127.0.0.1/48178

done.
```

`ServerMode = Super` confirms [Figure 2's default](#servermode-three-execution-models) from inside a client, and the empty "explicitly set" table is itself informative: this server runs on stock defaults, every one of which `RDB$CONFIG` still reports with its effective value.

### fb-cpp sample — [`samples/fb-cpp/deployment.cpp`](samples/fb-cpp/deployment.cpp)

The same self-portrait through [fb-cpp](https://github.com/asfernandes/fb-cpp) (vendored at [`extern/fb-cpp`](extern/fb-cpp)), the modern C++20 wrapper over the OO API. The instructive diff is where type conversion lives: the OO-API sample coerces every output column to `VARCHAR` server-side so its message buffer only ever holds strings, while fb-cpp lets the queries stay plain `SELECT` and converts client-side — `getString(0)` renders numbers and booleans, `getBool(2)` reads `RDB$CONFIG_IS_SET` as a real `bool`, and every fetch comes back as `std::optional`, so the unset `WireCrypt` value surfaces as an empty optional handled with `value_or("<null>")` rather than a NULL-indicator check.

```sh
cmake -B build samples && cmake --build build   # needs libboost-dev + libboost-filesystem-dev
./build/fbcpp_deployment
```

Verified: the three layers report the same facts as the OO-API run — ODS `14.0`, page size `8192`, sweep interval `20000`, `ServerMode Super` among 69 `RDB$CONFIG` settings all `is_set=false`, engine `6.0.0` over `TCPv4` with `ChaCha64` wire encryption — with the empty explicitly-set table rendered as "(none — this server runs on stock defaults)".

### JavaScript sample — [`samples/nodejs/deployment.js`](samples/nodejs/deployment.js)

The same three layers through node-firebird (`cd samples/nodejs && node deployment.js`). Verified with node-firebird 2.27: the session facts now agree with the fbclient runs — `WIRE_CRYPT_PLUGIN  ChaCha64`, where the 2.11 release, implementing only the older Arc4, reported `Arc4`. The lesson the old delta taught still holds — the wire-encryption plugin is a per-session deployment fact, negotiated by each client, that `RDB$CONFIG`'s server-wide `WireCrypt` row cannot show — and the C# twin [below](#c-sample--samplescsharpsamplesdeploymentcs) still demonstrates it with `Arc4`.

### Rust sample — [`samples/rust/src/bin/deployment.rs`](samples/rust/src/bin/deployment.rs)

The same three layers through [rsfbclient](https://github.com/fernandobatels/rsfbclient), Rust's Firebird client (`cd samples/rust && cargo run --bin deployment`). Rows come back as typed tuples — `query_first` yields an `Option<(Option<String>,)>`, and `RDB$CONFIG_IS_SET` lands in a real Rust `bool` much as fb-cpp's `getBool` does, with NULL handled by `Option` rather than indicator checks. Because these samples default to rsfbclient's *native* backend (dyn-linked libfbclient), the session facts are the C++ runs' own: `WIRE_CRYPT_PLUGIN` is `ChaCha64` again. The sample closes with a driver gap that is typed *too* literally — `SystemInfos::server_engine()` parses `ENGINE_VERSION` into an enum that stops at V5, so against this server the typed accessor refuses the very value the raw context variable reports happily.

Verified: the same facts against its scratch database — ODS `14.0`, page size `8192`, sweep interval `20000`, forced writes `1`, `ServerMode Super` among 69 settings all `set in config: false`, engine `6.0.0` over `TCPv4` with `ChaCha64` — and then `rsfbclient server_engine() on this server: error: Version not detected: 6.0.0`. Deployments outlive driver assumptions.

### Free Pascal sample — [`samples/fpc/deployment.pas`](samples/fpc/deployment.pas)

The same three layers through [fbintf](https://github.com/MWASoftware/fbintf) (vendored at [`extern/fbintf`](extern/fbintf)), MWA Software's Firebird Pascal API — the layer under IBX — driving the same libfbclient behind COM-style reference-counted interfaces (`make -C samples/fpc bin/deployment && samples/fpc/bin/deployment`). Everything is plain SQL, and the surface is one call deep: `A.OpenCursorAtStart(Tr, sql)` prepares, executes, and positions on the first row in one step, columns come back by index with `R[0].IsNull` and `R[0].AsString`, and column names for the isql-style table arrive through `R.GetStatement.MetaData`. Like fb-cpp and unlike the OO-API sample, nothing is coerced to `VARCHAR` server-side — `AsString` converts client-side, which is why `RDB$CONFIG_IS_SET` prints as fbintf's lowercase `false` where the server-rendered runs print `FALSE`. Where rsfbclient's typed `server_engine()` accessor chokes on version 6, fbintf has no such enum to outgrow: the read-only, read-committed transaction is just `StartTransaction([isc_tpb_read, isc_tpb_nowait, isc_tpb_read_committed, isc_tpb_rec_version], taCommit)` and `ENGINE_VERSION` is whatever string the context variable returns.

Verified: the same self-portrait against the shared `employee` database — ODS `14.0`, page size `8192`, sweep interval `20000`, forced writes `1`, `ServerMode Super` among 69 `RDB$CONFIG` settings all `false`, the explicitly-set table again empty, and engine `6.0.0` over `TCPv4` with `ChaCha64` from `127.0.0.1`.

### Python sample — [`samples/python/deployment.py`](samples/python/deployment.py)

The same three SQL layers through [firebird-driver](https://github.com/FirebirdSQL/python3-driver), the FirebirdSQL project's own Python driver over libfbclient (`python3 samples/python/deployment.py`), plus two layers that need no SQL at all, because the driver exposes both info APIs as typed properties. `con.info` answers from the attachment's `isc_info_*` items — `page_size`, `ods`, `page_cache_size`, `sweep_interval`, and `write_mode` as an enum (`SYNC` is forced writes on) — and `srv.info`, on a `service_mgr` attachment, answers the questions an operator would otherwise ask a shell on the server: the install's home directory, security database, lock and message directories, and which database files are attached right now. (As in the [backup twin](backup-and-recovery.md#python-sample--samplespythonbackuppy), the sample registers the host with `driver_config` before `connect_server()`; an unregistered name silently reaches the *embedded* service manager of the Python process instead of the server's.) As in the fb-cpp, Rust and Free Pascal runs, conversion is client-side, so `RDB$CONFIG_IS_SET` prints as Python's `False`.

Verified: the SQL layers match the other runs — `/opt/firebird/examples/empbuild/employee.fdb`, ODS `14.0`, page size `8192`, 2048 buffers, sweep interval `20000`, forced writes `1`, `ServerMode Super`, engine `6.0.0` over `TCPv4` with `ChaCha64` — with one deployment drift since those runs, which is exactly what this document says `RDB$CONFIG` is for: this server now reports 70 settings, and the "explicitly set" table is no longer empty but shows `ExternalFileAccess = Restrict /tmp/fbhandson` with source `firebird.conf`. The two driver-only layers:

```text
== con.info: the same facts as isc_info_* items, no SQL ==
  name                   /opt/firebird/examples/empbuild/employee.fdb
  ODS                    14.0
  page size              8192
  page cache size        2048
  sweep interval         20000
  write mode             SYNC
  pages allocated        401

== srv.info: the install tree, from the service manager ==
  server version         6.0.0.2182
  architecture           Firebird/Linux/AMD/Intel/x64
  home directory         /opt/firebird/
  security database      /opt/firebird/security6.fdb
  lock directory         /tmp/firebird/
  message directory      /opt/firebird/
  attached databases     /opt/firebird/examples/empbuild/employee.fdb
```

### Go sample — [`samples/go/deployment/main.go`](samples/go/deployment/main.go)

The same three SQL layers through [firebirdsql](https://github.com/nakagami/firebirdsql), a pure-Go wire-protocol driver behind `database/sql` (`cd samples/go && go run ./deployment`), plus the service-manager layer that the Python twin reaches through `srv.info`. Here it comes from the driver's own `ServiceManager` (`GetServerVersionString`, `GetArchitecture`, `GetHomeDir`, `GetSecurityDatabasePath`, `GetLockFileDir`, `GetMsgFileDir`, `GetSvrDbInfo`), so a Go client with no `libfbclient` installed can still see where and how the server is installed. The session facts belong to this client. Like node-firebird 2.27, firebirdsql negotiates **`ChaCha64`**, like `libfbclient`, for both the database and the service attachment. `RDB$CONFIG_IS_SET` arrives as a Go `bool`, so it is rendered client-side as `false`.

Verified output (excerpt):

```text
== RDB$CONFIG: effective configuration (selected of 70 settings) ==
RDB$CONFIG_NAME     RDB$CONFIG_VALUE            RDB$CONFIG_IS_SET
------------------- --------------------------- -----------------
DatabaseAccess      Full                        false
DefaultDbCachePages 2048                        false
MaxParallelWorkers  1                           false
SecurityDatabase    /opt/firebird/security6.fdb false
ServerMode          Super                       false
WireCrypt           <null>                      false

== settings explicitly set in config files ==
RDB$CONFIG_NAME    RDB$CONFIG_VALUE        RDB$CONFIG_SOURCE
------------------ ----------------------- -----------------
ExternalFileAccess Restrict /tmp/fbhandson firebird.conf

== SYSTEM context: this engine, this session ==
  ENGINE_VERSION         6.0.0
  DB_NAME                /opt/firebird/examples/empbuild/employee.fdb
  NETWORK_PROTOCOL       TCPv4
  WIRE_CRYPT_PLUGIN      ChaCha64
  CLIENT_ADDRESS         127.0.0.1/35636

== service_mgr: the install tree, from firebirdsql's ServiceManager ==
  server version         LI-T6.0.0.2182 Firebird 6.0 3e1aacb
  architecture           Firebird/Linux/AMD/Intel/x64
  home directory         /opt/firebird/
  security database      /opt/firebird/security6.fdb
  lock directory         /tmp/firebird/
  message directory      /opt/firebird/
  attached now           1 attachments, 1 databases: /opt/firebird/examples/empbuild/employee.fdb
  service wire cipher    ChaCha64
```

The `MON$DATABASE` layer matches the other runs: ODS `14.0`, page size `8192`, 2048 buffers, sweep interval `20000`, forced writes `1`. The explicitly-set table shows the same `ExternalFileAccess` drift that the Python run found.

### Java sample — [`samples/java/src/main/java/fbsamples/Deployment.java`](samples/java/src/main/java/fbsamples/Deployment.java)

The same three SQL layers through [Jaybird](https://github.com/FirebirdSQL/jaybird), the FirebirdSQL JDBC driver, on its pure-Java wire protocol (`cd samples/java && mvn -q compile exec:exec -Dsample=Deployment`), plus the two info APIs that the Python twin reaches through typed properties. Jaybird has no typed wrappers for most of these items, but its GDS-ng layer exposes the raw calls, and the twin decodes the `{item, 2-byte length, little-endian value}` clumplets itself, as a `libfbclient` caller would. `FbDatabase.getDatabaseInfo()` answers `isc_info_ods_version`, `page_size`, `num_buffers`, `sweep_interval`, `forced_writes` and `allocation`. `FBServiceManager.attachServiceManager()` returns an `FbService` whose `getServiceInfo()` reports the install tree and the `isc_info_svc_svr_db_info` block of databases attached right now. The session facts differ from the other twins in one place. Jaybird's pure-Java wire crypt negotiates **`ChaCha`**, the 32-bit-counter variant, where `libfbclient` and firebirdsql pick `ChaCha64` and node-firebird gets `Arc4`. `RDB$CONFIG_IS_SET` arrives as a Java `Boolean`.

Verified output (excerpt):

```text
== SYSTEM context: this engine, this session ==
  ENGINE_VERSION         6.0.0
  DB_NAME                /opt/firebird/examples/empbuild/employee.fdb
  NETWORK_PROTOCOL       TCPv4
  WIRE_CRYPT_PLUGIN      ChaCha
  CLIENT_ADDRESS         127.0.0.1/57758

== FbDatabase.getDatabaseInfo: isc_info_* items, no SQL ==
  ODS                    14.0
  page size              8192
  page buffers           2048
  sweep interval         20000
  forced writes          1
  pages allocated        401
  (driver properties)    wireCrypt=DEFAULT, protocol 19, encrypted true

== FbService.getServiceInfo: the install tree, from service_mgr ==
  server version         LI-T6.0.0.2182 Firebird 6.0 3e1aacb
  architecture           Firebird/Linux/AMD/Intel/x64
  home directory         /opt/firebird/
  security database      /opt/firebird/security6.fdb
  lock directory         /tmp/firebird/
  message directory      /opt/firebird/
  attached now           1 attachments, 1 databases: /opt/firebird/examples/empbuild/employee.fdb
```

The `MON$DATABASE` and `RDB$CONFIG` layers match the Go run row for row: ODS `14.0`, page size `8192`, 2048 buffers, sweep interval `20000`, forced writes `1`, 70 settings, `ServerMode Super`, and the same `ExternalFileAccess = Restrict /tmp/fbhandson` as the only explicitly set entry.

### C# sample — [`samples/csharp/Samples/Deployment.cs`](samples/csharp/Samples/Deployment.cs)

The same three SQL layers through [FirebirdClient](https://github.com/FirebirdSQL/NETProvider), the FirebirdSQL ADO.NET provider, on its managed wire implementation (`cd samples/csharp && dotnet run -- Deployment`), plus the two info APIs. Where Jaybird hands out raw clumplets, this provider has typed wrappers like the Python twin. `FbDatabaseInfo` has one method per `isc_info_*`/`fb_info_*` item (`GetOdsVersion`, `GetPageSize`, `GetNumBuffers`, `GetForcedWrites` as a `bool`, `GetAllocationPages`, `GetWireCrypt`, `GetProtocolVersion`). `FbServerProperties` returns the service manager's install tree and, through `GetDatabasesInfo()`, the databases attached right now. The session facts differ from the other twins in one place. The managed client negotiates protocol 16 and wire-crypt **`Arc4`** (with the default `WireCrypt=Enabled`), the same as node-firebird, where `libfbclient` and firebirdsql pick `ChaCha64` and Jaybird picks `ChaCha`. `RDB$CONFIG_IS_SET` arrives as a `System.Boolean`.

Verified output (excerpt):

```text
== SYSTEM context: this engine, this session ==
  ENGINE_VERSION         6.0.0
  DB_NAME                /opt/firebird/examples/empbuild/employee.fdb
  NETWORK_PROTOCOL       TCPv4
  WIRE_CRYPT_PLUGIN      Arc4
  CLIENT_ADDRESS         127.0.0.1/57080

== FbDatabaseInfo: isc_info_* items, no SQL ==
  ODS                    14.0
  page size              8192
  page buffers           2048
  sweep interval         20000
  forced writes          True
  pages allocated        401
  wire crypt plugin      Arc4   (protocol 16, connection string WireCrypt=Enabled)
  db crypt plugin        <none>

== FbServerProperties: the install tree, from service_mgr ==
  server version         LI-T6.0.0.2182 Firebird 6.0 3e1aacb
  architecture           Firebird/Linux/AMD/Intel/x64
  home directory         /opt/firebird/
  lock directory         /tmp/firebird/
  message directory      /opt/firebird/
  attached now           1 attachments, 1 databases: /opt/firebird/examples/empbuild/employee.fdb
```

The `MON$DATABASE` and `RDB$CONFIG` layers match the Go and Java runs row for row: ODS `14.0`, page size `8192`, 2048 buffers, sweep interval `20000`, forced writes `1`, 70 settings, `ServerMode Super`, and `ExternalFileAccess = Restrict /tmp/fbhandson` as the only explicitly set entry.

### Things to try

- Run the C++ sample with an `xnet://` or `inet6://` URL (or embedded, with a direct path and `FIREBIRD=` set) and watch `NETWORK_PROTOCOL`, `CLIENT_ADDRESS` and `WIRE_CRYPT_PLUGIN` change while `RDB$CONFIG` stays identical — deployment facts vs session facts.
- Point the sample at a scratch database created with `gfix -sweep 0` or different page size to see `MON$DATABASE` track the per-database knobs.
- List the whole `RDB$CONFIG` (drop the `WHERE`) and diff it between two databases on the same server after giving one a `databases.conf` override — the merged-config architecture made visible.
- Compare `SELECT RDB$GET_CONTEXT('SYSTEM','SESSION_TIMEZONE') FROM RDB$DATABASE` from both drivers — client-configured deployment state travelling in the attach DPB.

### Debugging this in C++ (gdb)

With a [debug build of the engine](debugging-firebird.md), the deployment machinery behind each output section can be watched being assembled:

```gdb
break Config::Config             # src/common/config/config.cpp:147 — firebird.conf being parsed into defaults
break ConfigFile::parse          # src/common/config/config_file.cpp:653 — each conf file tokenized
break expandDatabaseName         # src/common/db_alias.cpp:488 — alias -> path via databases.conf
break JProvider::attachDatabase  # src/jrd/jrd.cpp:1585 — the engine-side attach that uses all of the above
break ConfigTable::getRecords    # src/jrd/ConfigTable.cpp:39 — RDB$CONFIG materialized on demand
break Monitoring::putDatabase    # src/jrd/Monitoring.cpp:923 — the MON$DATABASE row being written
```

The second `Config::Config` constructor (`config.cpp:181`, taking a `base` Config) is the per-database override merge from the [aliases section](#aliases-and-per-database-configuration) — its backtrace runs through `expandDatabaseName`, showing that alias resolution and configuration layering are literally the same step. `ConfigTable::getRecords` demonstrates that `RDB$CONFIG` is a **virtual** table: no pages, just the in-memory `Config` object serialized per query — which is why the sample's snapshot always reflects the configuration *this* attachment got at attach time.

## Further research

**Firebird**

- The config files themselves (`firebird.conf`, `databases.conf`, `plugins.conf`, `replication.conf`) are the primary reference, each heavily commented; [`doc/README.superclassic`](https://github.com/FirebirdSQL/firebird/blob/master/doc/README.superclassic) for the `ServerMode` variants.
- [`firebirdsql/firebird` Docker image](https://hub.docker.com/r/firebirdsql/firebird) and [`firebird-docker`](https://github.com/FirebirdSQL/firebird-docker) — the official container.
- The [main paper](README.md#firebird-3-2016-unified-server-providers-and-plugins) (`ServerMode`, providers), and the [HA](high-availability.md), [backup](backup-and-recovery.md), [monitoring](monitoring-and-tuning.md) and [pooling](connection-pooling.md) documents for the operational tasks around a running server.

**PostgreSQL**

- [Server configuration](https://www.postgresql.org/docs/current/runtime-config.html), [`pg_hba.conf`](https://www.postgresql.org/docs/current/auth-pg-hba-conf.html), [Creating a database cluster](https://www.postgresql.org/docs/current/creating-cluster.html), [official `postgres` image](https://hub.docker.com/_/postgres).

**MySQL**

- [Option files](https://dev.mysql.com/doc/refman/8.4/en/option-files.html), [official `mysql` image](https://hub.docker.com/_/mysql).

**SQLite**

- [The One-File Advantage](https://sqlite.org/onefile.html) — why SQLite's "deployment" is just a file.
