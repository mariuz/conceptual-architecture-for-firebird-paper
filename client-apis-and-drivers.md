# Client APIs and Drivers Across Languages

An engine is only as useful as the ways you can talk to it. This document describes how applications connect to Firebird — the two C-level APIs the engine exposes (the modern **object-oriented API** and the legacy **ISC API**), the two architectural strategies drivers use to reach the server (wrap the client library, or re-implement the wire protocol), and the driver ecosystem across languages — grounded in the vendored headers and the runnable [`samples/`](samples/) in this repository, then compared with how PostgreSQL, MySQL and SQLite expose client access.

It is the natural bookend to the [wire-protocol document](firebird-wire-protocol.md) (what the pure-protocol drivers implement) and the [samples](samples/README.md) (working OO-API C++ and pure-JS clients), and it complements the [embedded comparison](embedded-architecture-comparison.md) (the same client library is also the embedded engine).

**Table of Contents**

* [Two C APIs: OO and ISC](#two-c-apis-oo-and-isc)
* [The object-oriented API](#the-object-oriented-api)
* [Two ways to build a driver](#two-ways-to-build-a-driver)
* [The driver ecosystem by language](#the-driver-ecosystem-by-language)
* [Worked examples in this repository](#worked-examples-in-this-repository)
* [Comparison: PostgreSQL, MySQL, SQLite](#comparison-postgresql-mysql-sqlite)
* [Discussion](#discussion)
* [Further research](#further-research)

## Two C APIs: OO and ISC

The Firebird client library (`fbclient`) exposes **two** C-level APIs, and every higher-level driver that wraps the library builds on one of them:

- **The ISC API** (`ibase.h`) — the original InterBase C API: flat `isc_*` functions (`isc_attach_database`, `isc_dsql_prepare`, `isc_dsql_execute`, `isc_dsql_fetch`, `isc_start_transaction`, …), status vectors, and the `XSQLDA` descriptor for binding columns and parameters. Stable, ubiquitous, and still fully supported, but verbose and untyped.
- **The object-oriented API** (`firebird/Interface.h`, since Firebird 3) — an interface-based C++ API obtained from a single entry point, `fb_get_master_interface()`. It is the *supported modern interface*, cleaner and safer, and the one used by this repository's [`samples/client_test.cpp`](samples/client_test.cpp) and [`samples/protocol_client.cpp`](samples/protocol_client.cpp).

Both APIs drive the same engine through the Y-valve (see the [main paper](README.md#top-level-architecture)); a program can even mix them. New code should use the OO API; the ISC API remains for compatibility and for the many mature drivers built on it.

## The object-oriented API

The OO API is a set of reference-counted C++ interfaces (`I*`) reached from the master interface. The object model an application walks:

```mermaid
flowchart TB
    M["fb_get_master_interface() → IMaster"]
    M --> U["IUtil (helpers, XPB builders)"]
    M --> P["IProvider (getDispatcher)"]
    P -->|"attach / create"| A["IAttachment (a database connection)"]
    A --> T["ITransaction"]
    A --> S["IStatement (prepare)"]
    S --> R["IResultSet (cursor)"]
    S --> MD["IMessageMetadata (row/param layout)"]
    A --> B["IBatch (bulk insert)"]
    A --> BL["IBlob"]
    A --> EV["IEvents (POST_EVENT callbacks)"]
    M --> SV["IService (service manager: gbak, gstat, users)"]
    ST["IStatus (error vector)"] -.every call.-> A
```

_Figure 1: The Firebird OO API object model — from IMaster to a connection (IAttachment), transactions, prepared statements, cursors, batches, blobs, events and services_

Notable interfaces beyond the basics: **`IBatch`** for high-throughput bulk insert (batched round-trips), **`IEvents`** for the asynchronous event mechanism (`POST_EVENT` in a trigger notifies listening clients — a lightweight pub/sub), **`IService`** for the service manager (backup, statistics, user management without SQL), and **`IMessageMetadata`** which describes a row's exact binary layout for zero-copy fetch. Errors flow through **`IStatus`**; the `ThrowStatusWrapper` used in the samples turns them into C++ exceptions.

Because it is *interface-based* rather than a flat function table, the OO API is unusual among database C APIs — it looks more like COM/CORBA than like libpq. That design is what lets the same interfaces describe client calls, plugins (auth, crypt, external engines — see [extensibility](extensibility.md)), and the engine itself.

## Two ways to build a driver

Every Firebird driver for a higher-level language takes one of two architectural paths — the same split described in the [wire-protocol document](firebird-wire-protocol.md#client-implementations-nodejs--typescript-and-others):

```mermaid
flowchart TB
    APP["Application (Java / .NET / Python / JS / ...)"]
    APP --> D1 & D2
    subgraph NB["Path A: wrap fbclient (native binding)"]
        D1["driver → fbclient (OO or ISC API) → wire/embedded"]
    end
    subgraph PP["Path B: re-implement the wire protocol (pure)"]
        D2["driver speaks the protocol itself → TCP → server"]
    end
    D1 --> SRV[("Firebird server / embedded")]
    D2 --> SRV
```

_Figure 2: The two driver strategies — bind to the native `fbclient` library, or re-implement the wire protocol in the host language_

- **Path A — wrap `fbclient`.** The driver calls the OO or ISC API through a native binding (JNI, P/Invoke, `ctypes`, N-API). It inherits protocol support, wire encryption, authentication plugins and **embedded mode** automatically, but requires the client library to be installed and a native build step.
- **Path B — re-implement the protocol.** The driver speaks the [wire protocol](firebird-wire-protocol.md) directly over a socket, including the SRP handshake and `op_crypt`. It is dependency-free and portable (no native library, works everywhere the language runs), at the cost of tracking protocol changes by hand — and it cannot do embedded (there is no server to talk to).

Both paths reach the same server; the choice is a trade-off between zero-dependency portability and automatic feature parity. This repository demonstrates both in Node.js: [`samples/nodejs/query.js`](samples/nodejs/query.js) (Path B, pure JS) and the OO-API C++ clients (Path A).

## The driver ecosystem by language

| Language | Driver | Strategy | Notes |
|---|---|---|---|
| **C / C++** | fbclient OO API / ISC API | native (is the library) | [`Interface.h`](https://github.com/FirebirdSQL/firebird/blob/master/src/include/firebird/Interface.h) / [`ibase.h`](https://github.com/FirebirdSQL/firebird/blob/master/src/include/firebird/ibase.h); the samples here |
| **Java** | [Jaybird](https://github.com/FirebirdSQL/jaybird) (JDBC) | **pure** (+ optional native) | Pure-Java wire protocol; the reference JDBC driver; jaybird-native adds NATIVE / EMBEDDED protocols over fbclient via JNA; used by the Java samples |
| **.NET** | [FirebirdSql.Data.FirebirdClient](https://github.com/FirebirdSQL/NETProvider) (ADO.NET) | **pure** (+ optional native) | Managed provider ([NuGet](https://www.nuget.org/packages/FirebirdSql.Data.FirebirdClient)); `ServerType=Embedded` drives fbclient through P/Invoke; Entity Framework support; used by the C# samples |
| **Python** | [firebird-driver](https://github.com/FirebirdSQL/python3-driver) | native (OO API via ctypes) | Official; [PyPI](https://pypi.org/project/firebird-driver/); DB-API 2.0; used by the Python samples |
| **Node.js / TS** | [node-firebird](https://github.com/hgourvest/node-firebird) | **pure** JS | Path B; used by the samples |
| | [node-firebird-driver-native](https://github.com/asfernandes/node-firebird-drivers) | native (OO API) | TypeScript, wraps fbclient |
| **PHP** | [PDO_Firebird](https://www.php.net/manual/en/ref.pdo-firebird.php) | native | Bundled PDO driver |
| **Perl** | [DBD::Firebird](https://github.com/pilcrow/perl-dbd-firebird) | native | DBI driver |
| **Go** | [nakagami/firebirdsql](https://pkg.go.dev/github.com/nakagami/firebirdsql) | **pure** Go | Path B; `database/sql` driver with its own Services, events and batch extras; used by the Go samples |
| **Delphi / C++Builder** | FireDAC / IBX | native | Native VCL/FMX access |
| **ODBC** | [Firebird ODBC driver](https://github.com/FirebirdSQL/firebird-odbc-driver) | native | For ODBC-consuming tools |

A pattern emerges: the **managed-runtime** drivers (Java, .NET, Go, and one of the Node options) tend to be **pure** re-implementations — because shipping a native library into a JVM/CLR/Go binary is painful, and the protocol is stable enough to track — while the **native-code** ecosystems (Python, PHP, Perl, Delphi, ODBC, C++) tend to **wrap fbclient**, inheriting embedded mode and every plugin for free.

## Worked examples in this repository

The [`samples/`](samples/) directory contains both driver strategies against the same server, all verified live (see [samples/README.md](samples/README.md) and the [wire-protocol document](firebird-wire-protocol.md#worked-examples)):

- [`samples/client_test.cpp`](samples/client_test.cpp) — the **OO API** in C++: `fb_get_master_interface()` → `IProvider` → `IAttachment` → `IStatement`/`IResultSet`, creating a database, running DDL and a cursor fetch (Path A, embedded).
- [`samples/protocol_client.cpp`](samples/protocol_client.cpp) — the OO API over TCP, introspecting the negotiated protocol/auth/crypt (Path A, networked).
- [`samples/nodejs/query.js`](samples/nodejs/query.js) — the pure-JS **node-firebird** driver (Path B).
- [`samples/nodejs/srp-handshake.js`](samples/nodejs/srp-handshake.js) — the wire protocol and SRP/Arc4 by hand, showing exactly what a Path-B driver must implement.

The essence of the OO API, from `client_test.cpp`:

```cpp
IMaster* master = fb_get_master_interface();
ThrowStatusWrapper status(master->getStatus());
IProvider* prov = master->getDispatcher();
IAttachment* att = prov->attachDatabase(&status, database, dpbLen, dpb);
ITransaction* tra = att->startTransaction(&status, 0, nullptr);
IResultSet* rs = att->openCursor(&status, tra, 0, sql, SQL_DIALECT_CURRENT,
                                 nullptr, nullptr, nullptr, nullptr, 0);
while (rs->fetchNext(&status, buffer) == IStatus::RESULT_OK) { /* ... */ }
```

versus the same round-trip in pure-JS node-firebird (`query.js`):

```js
Firebird.attach(options, (err, db) => {
  db.query('select ... from employee', (err, rows) => { /* ... */ });
});
```

## Comparison: PostgreSQL, MySQL, SQLite

| Aspect | **Firebird** | **PostgreSQL** | **MySQL** | **SQLite** |
|---|---|---|---|---|
| Native C client | `fbclient` (OO API + ISC API) | `libpq` | `libmysqlclient` / Connector/C | The library itself (`sqlite3.h`) |
| Client/server protocol | Yes (documented in tree) | Yes ([documented](https://www.postgresql.org/docs/current/protocol.html)) | Yes (documented) | **None** (in-process) |
| Pure-language drivers | Jaybird, .NET, node-firebird, Go | pgjdbc, Npgsql, node-postgres, … | Connector/J, mysql2, Go, … | **N/A** (bindings only) |
| Native-binding drivers | Python, PHP, Perl, ODBC, Delphi | psycopg (libpq), … | many (libmysqlclient) | **All** (every binding wraps the C lib) |
| Embedded via same lib | **Yes** (client lib = engine) | No | No | Yes (there is only the lib) |
| Standard API shape | OO C++ interfaces (+ flat ISC) | Flat C (`libpq`) | Flat C | Flat C |
| Async events | `IEvents` / `POST_EVENT` | `LISTEN`/`NOTIFY` | No (poll) | No |
| Service/admin API | `IService` (service manager) | libpq + SQL | C API + SQL | N/A |
| Connection pooling | Driver-level / external | Driver / PgBouncer | Driver / ProxySQL | N/A (no connections) |

## Discussion

**SQLite is the categorical outlier: it has no client API at all, only bindings.** Because it is an [in-process library](embedded-architecture-comparison.md), every "driver" (`better-sqlite3`, Python's stdlib `sqlite3`, Xerial JDBC) is a thin binding to the same C library linked into the process — there is no protocol, no connection, no network client. The three server databases each expose a C client library *and* a documented wire protocol, which is precisely what enables their rich ecosystems of both native-binding and pure-language drivers. This is the client-side reflection of the [embedded-vs-server divide](embedded-architecture-comparison.md) that runs through the whole series.

**Firebird's distinctive client-side trait is the OO API and the embedded/networked duality.** Where PostgreSQL, MySQL and SQLite all offer a *flat C* client API, Firebird's modern API is *interface-based* C++ — closer to COM than to libpq — and the same `fbclient` that a networked driver binds to is also the embedded engine, so a native-binding driver gets embedded mode for free (a driver for PostgreSQL or MySQL cannot). The cost is that the OO API is less trivially wrapped by a `ctypes`-style FFI than a flat C API, which is part of why several Firebird drivers chose the pure-protocol path.

**The native-vs-pure split is universal, and the runtime decides.** All three server databases show the same pattern Firebird does: managed runtimes (JVM, CLR, Go) favour pure-protocol drivers (pgjdbc, Npgsql, Connector/J, node-postgres, mysql2 all re-implement their protocol), while native ecosystems (Python's psycopg, PHP) often wrap the C client. The Firebird ecosystem is a faithful instance of this — Jaybird, .NET and node-firebird are pure; Python, PHP, Perl and ODBC wrap `fbclient`. The engineering trade-off is identical everywhere: zero-dependency portability versus automatic feature parity (encryption, new auth plugins, embedded) inherited from the vendor's library.

## Hands-on: samples, tests and debugging

### C++ sample — [`samples/cpp/api_styles.cpp`](samples/cpp/api_styles.cpp)

The [two C APIs](#two-c-apis-oo-and-isc) side by side in one file, running one identical `SELECT` (the engine version) through each. The ISC half is the full legacy liturgy: a DPB assembled byte by byte (tag, length, payload), a 20-slot `ISC_STATUS_ARRAY` checked after every call and rendered by walking the vector with `fb_interpret`, the `allocate → prepare → execute → fetch` DSQL lifecycle, and an `XSQLDA` descriptor whose one `XSQLVAR` the *caller* must point at storage honouring the declared type (a VARCHAR's 2-byte length prefix included). The OO half does the same work in five lines through [`fb_sample.h`](samples/cpp/fb_sample.h) — `IXpbBuilder` builds the DPB, `ThrowStatusWrapper` turns the status vector into exceptions, `IMessageMetadata` replaces the XSQLDA. Same process, same `fbclient`, same [Y-valve](README.md#top-level-architecture) underneath both. (For the OO API written out longhand rather than through the helper, see [`samples/client_test.cpp`](samples/client_test.cpp); for the pure-protocol Path B in C++-free form, the [wire-protocol document](firebird-wire-protocol.md#worked-examples).)

```sh
cmake -B build samples && cmake --build build
./build/api_styles               # default: inet://localhost/employee
```

Verified output:

```text
[ISC API] engine version = 6.0.0
[OO API ] engine version = 6.0.0
same engine, same Y-valve, two API styles. done.
```

### fb-cpp sample — [`samples/fb-cpp/api_styles.cpp`](samples/fb-cpp/api_styles.cpp)

The same `SELECT` through [fb-cpp](https://github.com/asfernandes/fb-cpp) (vendored at [`extern/fb-cpp`](extern/fb-cpp)), the modern C++20 wrapper over the OO API — a *third* rung on the ladder this document climbs. Where the ISC half needed ~70 lines of DPB bytes, status vectors and XSQLDA bookkeeping, and the OO half five lines through the helper, the fb-cpp version is the whole program in four objects: `Client{"fbclient"}` loads the library, `Attachment` takes an options object (`defaultOptions().setConnectionCharSet("NONE")`) instead of a hand-built DPB, `Transaction` and `queryScalar<std::string>` replace the prepare/execute/fetch lifecycle, and the nullable result arrives as a `std::optional`. RAII replaces `release()` bookkeeping and one typed exception hierarchy replaces both error models. All three styles load the same `fbclient` and meet at the same Y-valve.

```sh
cmake -B build samples && cmake --build build   # needs libboost-dev + libboost-filesystem-dev
./build/fbcpp_api_styles
```

Verified: prints `[fb-cpp ] engine version = 6.0.0` — the same engine version the ISC and OO halves report — followed by `same engine, same Y-valve, a third API style. done.`

### JavaScript sample — [`samples/nodejs/query.js`](samples/nodejs/query.js)

The JavaScript counterpart is the existing [`query.js`](samples/nodejs/query.js) (`cd samples/nodejs && node query.js`), and the architectural point is *which path it takes*: node-firebird is a **Path B** driver ([Figure 2](#two-ways-to-build-a-driver)) — no `fbclient` is loaded at all; the driver re-implements the wire protocol, SRP and the wire ciphers in JavaScript. So where `api_styles.cpp` shows two APIs over one client library, `query.js` shows no client library whatsoever — the two driver strategies of this document, both verified against the same server (re-run output in the [wire-protocol document](firebird-wire-protocol.md#worked-examples)).

### Rust sample — [`samples/rust/src/bin/api_styles.rs`](samples/rust/src/bin/api_styles.rs)

The Rust twin through [rsfbclient](https://github.com/fernandobatels/rsfbclient), Rust's Firebird client (`cd samples/rust && cargo run --bin api_styles`), and its contribution to this document is that it contains *both* driver strategies of [Figure 2](#two-ways-to-build-a-driver) behind one API: `builder_native().with_dyn_link().with_remote()` loads the same `libfbclient` the C++ sample links and drives its `isc_*` entry points (the legacy half's DPB and descriptor bookkeeping written once, inside the driver), while `builder_pure_rust()` is an independent reimplementation of the wire protocol — no client library, no Y-valve, just sockets, the same Path B node-firebird takes. The same `query_first` call runs the same `SELECT` through both, and a shared `SystemInfos` trait (`db_name()`, `server_engine()`) answers over either stack. One typed convenience lags honestly: `server_engine()` parses `ENGINE_VERSION` into an `EngineVersion` enum that ends at V5, so against Firebird 6 the wrapper errors while the raw query underneath succeeds.

Verified: both backends report `engine version = 6.0.0` — the native line annotated `(isc_* calls inside libfbclient)`, the pure-Rust line `(op_attach/op_execute on a socket)` — and both resolve `db_name()` to the same server-side file `/opt/firebird/examples/empbuild/employee.fdb`; `server_engine()` fails with `error: Version not detected: 6.0.0`, the enum-stops-at-V5 driver-lag delta stated in the code.

### Free Pascal sample — [`samples/fpc/api_styles.pas`](samples/fpc/api_styles.pas)

The same query through [fbintf](https://github.com/MWASoftware/fbintf) (vendored at [`extern/fbintf`](extern/fbintf)), MWA Software's Firebird Pascal API — the layer under IBX (`make -C samples/fpc bin/api_styles && samples/fpc/bin/api_styles`) — and its contribution to this document is that fbintf *vendors both C APIs* of the [two-API section](#two-c-apis-oo-and-isc): `TFB25ClientAPI` built on the `isc_*` entry points and XSQLDA, `TFB30ClientAPI` built on `IMaster`, both hidden behind the one `IFirebirdAPI` interface, with the loader auto-selecting the OO binding whenever fbclient exports `fb_get_master_interface`. The sample subclasses the loader (`TLegacyOnlyLibrary`, overriding `GetFirebird3API` to return nil) to force the legacy fallback next to the default, then runs one identical `RunQuery` procedure through both — the same `AllocateDPB`/`OpenDatabase`/`OpenCursorAtStart` Pascal code driving XSQLDA descriptors in one half and `IMessageMetadata` in the other, against the same Y-valve in the same process. Where the C++ sample writes the two liturgies out by hand, fbintf shows them fully abstracted: the style becomes a loader decision, not a coding style.

Verified: the legacy binding reports `GetImplementationVersion = 2.5, OO master interface used = FALSE` — the API *level* it models, not the library it drives — and still answers `engine version = 6.0.0`; the default binding reports `6.0` / `TRUE` and the same `6.0.0`, closing with `same engine, same Y-valve, two API styles behind one IFirebirdAPI`.

### Python sample — [`samples/python/api_styles.py`](samples/python/api_styles.py)

The Python twin through [firebird-driver](https://github.com/FirebirdSQL/python3-driver), the FirebirdSQL project's own driver and the Python row of the [driver table](#the-driver-ecosystem-by-language) (`python3 samples/python/api_styles.py`). firebird-driver is a **Path A** driver — a `ctypes` binding of `libfbclient`'s OO API — and because `ctypes` can call any exported C function, one Python file reaches *all three* rungs of this document's ladder against the one library the driver loaded (`get_api().client_library`). The **ISC** rung is the C++ liturgy transcribed into `ctypes`: the DPB built byte by byte, a 20-slot status vector walked with `fb_interpret`, `ibase.h`'s `XSQLDA`/`XSQLVAR` re-declared as `ctypes.Structure`s field for field, and a `Varying` struct the caller points `sqldata` at (`SQL_VARYING + 1` for the null indicator). The **OO** rung is the driver's own `firebird.driver.interfaces` layer — `master.get_dispatcher()` is the Y-valve, an `IXpbBuilder` makes the DPB, failed calls raise `DatabaseError` instead of filling a vector, and `IMessageMetadata.get_offset()` replaces the XSQLDA — and the **driver** rung is the DB-API 2.0 surface built on top of it: `connect()`, `cursor().execute().fetchone()`. Where fbintf turns the API style into a loader decision, firebird-driver lets you step down a level at will, because each layer is exported.

Verified output:

```text
libfbclient: /opt/firebird/lib/libfbclient.so

[ISC API] engine version = 6.0.0
[OO API ] engine version = 6.0.0
[driver ] engine version = 6.0.0
same engine, same Y-valve, three API levels. done.
```

The ISC rung's error path is live too: pointed at `/nonexistent/x.fdb`, `check()` prints `ISC error in isc_attach_database:` followed by the three `fb_interpret` lines of the status vector (`I/O error during "open" operation ...`, `Error while trying to open file`, `No such file or directory`).

### Go sample — [`samples/go/api_styles/main.go`](samples/go/api_styles/main.go)

The Go twin through [firebirdsql](https://github.com/nakagami/firebirdsql), the Go row of the [driver table](#the-driver-ecosystem-by-language) (`cd samples/go && go run ./api_styles`). firebirdsql is a **Path B** driver, a pure-Go implementation of the wire protocol, Srp256 and ChaCha64 wire crypt. It loads no `libfbclient`, so there is no ISC/OO pair to climb down to. Its levels are Go's own:

- **`database/sql`**: the portable, pooled surface, with typed `Scan`.
- **The driver connection.** Reached through `sql.Conn.Raw`, this is `database/sql/driver`'s raw `Prepare` → `Query` → `Next(dest []driver.Value)` row protocol. Under `charset=NONE` the VARCHAR arrives as raw `[]uint8`, which `database/sql` had silently converted to a string. The driver's extras live at this level too: `ProtocolVersion()`, `WireCipher()`, and `ExecImmediate` (`op_execute_immediate`, with no statement handle).
- **The Services API**, which the same driver also speaks itself.

The error model is the status vector as a Go value: `*firebirdsql.FbError` carries the GDS codes, SQLCODE and SQLSTATE that the C++ ISC half reads out of `ISC_STATUS` slots with `fb_interpret`.

Verified output:

```text
[database/sql ] engine version = 6.0.0
[driver.Conn  ] engine version = 6.0.0   (driver.Value []uint8; protocol 19, ChaCha64, no libfbclient)
[driver.Conn  ] ExecImmediate("set decfloat round half_even") ok
[service_mgr  ] server version = LI-T6.0.0.2182 Firebird 6.0 3e1aacb
[error model  ] attach /nonexistent/x.fdb ->
    I/O error during "open" operation for file "//nonexistent/x.fdb"
    Error while trying to open file
    No such file or directory
    GDSCodes [335544344 335544734]  SQLCode -902  SQLState 08001
one wire protocol, no client library, three Go levels. done.
```

The three message lines are the ones the Python twin's `fb_interpret` walk prints for the same failure, decoded here by Go code that only shares the wire format with `libfbclient`.

### Java sample — [`samples/java/src/main/java/fbsamples/ApiStyles.java`](samples/java/src/main/java/fbsamples/ApiStyles.java)

The Java twin through [Jaybird](https://github.com/FirebirdSQL/jaybird), the Java row of the [driver table](#the-driver-ecosystem-by-language) (`cd samples/java && mvn -q compile exec:exec -Dsample=ApiStyles`). Jaybird is the only driver here that uses **both** paths in one package, and the twin goes down through its levels:

- **JDBC over PURE_JAVA**: the portable surface, with a typed `getString()`. The `FbDatabase` underneath is `V19Database`, Jaybird's own wire-protocol implementation.
- **The GDS-ng layer of the same attachment.** `FirebirdConnection.getFbDatabase()` exposes the API that comes closest to the C++ descriptor work. `FbStatement.prepare` produces a `RowDescriptor` whose field is SQL type 449 (`SQL_VARYING` + 1 for nullable, length 255). `execute` and `fetchRows` then pass the raw column bytes to a `StatementListener`, and `FbDatabase.executeImmediate` runs a statement with no statement handle.
- **JDBC over NATIVE.** `jdbc:firebird:native://` maps `libfbclient` with JNA, and its `JnaDatabase` drives it through the *legacy ISC API* (`isc_attach_database`, `isc_dsql_prepare`, XSQLDA), the calls in the C++ sample's first half, behind the same JDBC interfaces.
- **The Services API**, which the driver also implements itself.

In the error model, the status vector becomes one `SQLException` whose message joins the `fb_interpret` lines with `; `. The first GDS code is returned by `getErrorCode()` and the SQLSTATE by `getSQLState()`.

Verified output:

```text
[JDBC, PURE_JAVA     ] engine version = 6.0.0   (FbDatabase: V19Database)
[GDS-ng FbStatement  ] engine version = 6.0.0   (sqltype 449, length 255, 5 raw bytes)
[GDS-ng FbDatabase   ] executeImmediate("set decfloat round half_even") ok
[JDBC, NATIVE        ] engine version = 6.0.0   (FbDatabase: JnaDatabase, isc_* calls via JNA)
[service_mgr         ] server version = LI-T6.0.0.2182 Firebird 6.0 3e1aacb
[error model         ] attach /nonexistent/x.fdb -> SQLException
    I/O error during "open" operation for file "/nonexistent/x.fdb"; Error while trying to open file; No such file or directory [SQLState:08001, ISC error code:335544344]
    getErrorCode() 335544344  getSQLState() 08001
one driver: its own wire protocol AND libfbclient's ISC API. done.
```

### C# sample — [`samples/csharp/Samples/ApiStyles.cs`](samples/csharp/Samples/ApiStyles.cs)

The .NET twin through [FirebirdClient](https://github.com/FirebirdSQL/NETProvider), the .NET row of the [driver table](#the-driver-ecosystem-by-language) (`cd samples/csharp && dotnet run -- ApiStyles`). The table lists it as pure, and its default is pure, but like Jaybird it holds both strategies in one package, and the twin goes down through its levels:

- **Portable ADO.NET.** `FirebirdClientFactory.Instance` used as a plain `DbProviderFactory`/`DbConnection`/`DbCommand`, with no Firebird type in the code.
- **The provider's own types on the same managed wire client.** `FbCommand`, a typed `FbDataReader` and `FbDatabaseInfo`, which carries the `isc_info_*` items. Underneath is an internal class per protocol version, here `Managed.Version16.GdsDatabase` at protocol 16, read by reflection.
- **`ServerType=Embedded`.** The same ADO.NET calls reach `Native.FesDatabase`, which P/Invokes `libfbclient` through the *legacy ISC API* (`isc_attach_database`, `isc_dsql_prepare`, XSQLDA), the calls in the C++ sample's first half. The public `FirebirdSql.Data.Client.Native.IFbClient` interface lists them. As in the [architecture comparison's C# twin](samples/csharp/Samples/ArchitectureComparison.cs), the remote route has to be written `[::1]:employee`, and the credentials go to `libfbclient` as `ISC_USER`/`ISC_PASSWORD`, because the native path sends no password in the DPB.
- **The Services API** (`FbServerProperties`), which the managed client also implements itself.

In the error model, the status vector becomes one `FbException`. `Message` holds the interpreted lines, `ErrorCode` the first GDS code, `SQLSTATE` the SQL state, and `Errors` the raw entries, including argument slots, which come back with `Number` 0.

Verified output:

```text
[ADO.NET DbProviderFactory] engine version = 6.0.0
[FbCommand / FbDataReader ] engine version = 6.0.0   (VARCHAR, protocol 16, Managed.Version16.GdsDatabase)
[ServerType=Embedded      ] engine version = 6.0.0   (Native.FesDatabase: isc_* calls via P/Invoke)
[FbServerProperties       ] server version = LI-T6.0.0.2182 Firebird 6.0 3e1aacb
[error model              ] attach /nonexistent/x.fdb -> FbException
    I/O error during "open" operation for file "/nonexistent/x.fdb"
    Error while trying to open file
    ErrorCode 335544344  SQLSTATE 08001  Errors[6].Number = 335544344 0 0 335544734 0 335544344
one provider: its own wire protocol AND libfbclient's ISC API. done.
```

### Things to try

- Break the password in `iscStyle()` and in `ooStyle()` and compare how the same `isc_login` error surfaces: `fb_interpret` loop output versus one `FbException` — the two error models of the [API table](#comparison-postgresql-mysql-sqlite).
- In the ISC half, set `out->sqln = 0` before `isc_dsql_prepare` and re-describe with `isc_dsql_describe` — the classic two-step dance every ISC-era driver performs when it doesn't know the column count in advance.
- Point the sample at an embedded path (`/tmp/fbhandson/api.fdb` with `FIREBIRD` unset, per the [debugging guide](debugging-firebird.md)) — both API styles work unchanged in-process: the embedded/networked duality of the [Discussion](#discussion).
- Change `SQL` to return two columns and extend the XSQLDA to `XSQLDA_LENGTH(2)` — the amount of new bookkeeping in the ISC half versus zero change in the OO half *is* the argument for the OO API.

### Debugging this in C++ (gdb)

The Y-valve is where the two styles converge, and a debug `fbclient` makes that visible (functions below verified in the vendored tree):

```gdb
break isc_attach_database        # src/yvalve/why.cpp:1640 — the ISC entry point...
break Dispatcher::attachDatabase # why.cpp:6492 — ...lands here, same as the OO call
break isc_dsql_prepare           # why.cpp:2671 — ISC prepare, XSQLDA in hand
break isc_dsql_fetch             # why.cpp:2545 — per-row fetch through the shim
break JProvider::attachDatabase  # src/jrd/jrd.cpp:1585 — engine side (embedded runs only)
```

The first two breakpoints demonstrate this document's central claim in a single backtrace: `isc_attach_database` (why.cpp:1640) does nothing but parse its handle-based arguments and call `dispatcher->attachDatabase(...)` (why.cpp:1661) — **the ISC API is a compatibility shim implemented on top of the OO API**, so `iscStyle()` and `ooStyle()` meet at the same `Dispatcher::attachDatabase`, which then walks the provider list (why.cpp:6585) exactly as Figure 6 of the main paper draws it. Run the sample against a local file path with `FIREBIRD` pointing at a debug build and the last breakpoint fires too, showing the whole journey ISC shim → Y-valve → Engine provider in one process; over TCP the trail instead disappears into the remote provider's `op_attach` (see the [wire-protocol hands-on](firebird-wire-protocol.md#hands-on-samples-tests-and-debugging)). Recipe: [debugging guide](debugging-firebird.md).

## Further research

**Firebird**

- [`doc/Using_OO_API.md`](https://github.com/FirebirdSQL/firebird/blob/master/doc/Using_OO_API.md) — the object-oriented API guide; [`Interface.h`](https://github.com/FirebirdSQL/firebird/blob/master/src/include/firebird/Interface.h) and [`ibase.h`](https://github.com/FirebirdSQL/firebird/blob/master/src/include/firebird/ibase.h) — the two APIs.
- This repository's [`samples/`](samples/README.md) (OO-API C++ and pure-JS clients) and the [wire-protocol document](firebird-wire-protocol.md) (what pure drivers implement).
- Drivers: [Jaybird (Java)](https://github.com/FirebirdSQL/jaybird), [.NET provider](https://github.com/FirebirdSQL/NETProvider), [Python firebird-driver](https://github.com/FirebirdSQL/python3-driver), [node-firebird](https://github.com/hgourvest/node-firebird) & [node-firebird-driver (TS)](https://github.com/asfernandes/node-firebird-drivers), [PDO_Firebird (PHP)](https://www.php.net/manual/en/ref.pdo-firebird.php), [DBD::Firebird (Perl)](https://github.com/pilcrow/perl-dbd-firebird), [firebirdsql (Go)](https://pkg.go.dev/github.com/nakagami/firebirdsql), [ODBC driver](https://github.com/FirebirdSQL/firebird-odbc-driver).

**PostgreSQL, MySQL, SQLite**

- PostgreSQL: [libpq](https://www.postgresql.org/docs/current/libpq.html) and the [frontend/backend protocol](https://www.postgresql.org/docs/current/protocol.html).
- MySQL: [C API (libmysqlclient)](https://dev.mysql.com/doc/c-api/8.4/en/) and [connectors](https://dev.mysql.com/doc/refman/8.4/en/connectors-apis.html).
- SQLite: [C/C++ interface](https://sqlite.org/c3ref/intro.html) — the only "driver" surface, wrapped by every language binding.
