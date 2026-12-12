# Security Architecture: Authentication, Encryption and Authorization

Database security has four largely independent layers: **who you are** (authentication), **what you may do** (authorization), **can anyone read the wire** (transport encryption), and **can anyone read the file** (at-rest encryption). This document describes how Firebird 6 implements all four — grounded in the vendored source (`src/auth/`, `src/plugins/crypt/`, `src/jrd/SystemPrivileges.h`, `examples/dbcrypt/`) and verified against a live server — and compares each layer with PostgreSQL, MySQL and SQLite.

It is a companion to the [main paper](README.md) and the other comparison documents. The authentication and wire-encryption material overlaps with the [wire-protocol document](firebird-wire-protocol.md), which covers the SRP handshake and the `op_crypt` cipher negotiation byte-by-byte; this document takes the architectural view across all four security layers and all four database systems, and adds at-rest encryption and authorization, which the wire document does not cover.

**Table of Contents**

* [The four layers](#the-four-layers)
* [Firebird authentication](#firebird-authentication)
* [Firebird wire encryption](#firebird-wire-encryption)
* [Firebird at-rest (database) encryption](#firebird-at-rest-database-encryption)
* [Firebird authorization](#firebird-authorization)
* [Setup (validated walk-through)](#setup-validated-walk-through)
* [Comparison: PostgreSQL, MySQL, SQLite](#comparison-postgresql-mysql-sqlite)
* [Discussion](#discussion)
* [Further research](#further-research)

## The four layers

```mermaid
flowchart TB
    C[Client] -->|"1 . AUTHENTICATION<br/>who are you?"| A["Auth plugin chain<br/>Srp256 / Srp / Win_Sspi / Legacy_Auth"]
    A -->|"2 . WIRE ENCRYPTION<br/>keyed by the auth session key"| W["WireCrypt: ChaCha64 / ChaCha / Arc4"]
    W -->|"3 . AUTHORIZATION<br/>what may you do?"| Z["SQL privileges + roles<br/>+ system privileges"]
    Z -->|"reads/writes"| D["4 . AT-REST ENCRYPTION<br/>DbCrypt plugin + KeyHolder<br/>page-level"]
    D --> F[("database.fdb")]

    classDef layer fill:#eef,stroke:#557;
    class A,W,Z,D layer;
```

_Figure 1: Firebird's four security layers — each is a distinct, pluggable mechanism_

A distinctive Firebird trait, visible in Figure 1 and developed below, is that layers 1 and 2 are **coupled**: authentication (SRP) produces a shared secret that *becomes* the wire-encryption key, so encryption is native to the database protocol rather than delegated to TLS. Layers 3 and 4 are fully independent and pluggable.

## Firebird authentication

Authentication is **plugin-based** and negotiated between client and server. The relevant configuration (defaults from `src/common/config/config.h`):

- `AuthServer = Srp256` — what the server accepts.
- `AuthClient = Srp256, Srp, Win_Sspi, Legacy_Auth` — what the client will try, in order.
- `UserManager = Srp` — which plugin's store `CREATE USER` writes to.

The shipped plugins (`src/auth/`):

- **Srp / Srp256 / Srp512** — [Secure Remote Password](https://www.rfc-editor.org/rfc/rfc2945) (SRP-6a), a **password-authenticated key exchange**: the password never crosses the wire, the server stores only a salted verifier, and both sides derive a shared session key. `Srp256` (SHA-256 client proof) is the default since Firebird 3.0.4. The full handshake and the differences from the SRP RFCs are documented in the [wire-protocol document](firebird-wire-protocol.md#srp-authentication-in-depth).
- **Legacy_Auth** — the pre-3.0 DES-based hashed password. Weak, off by default on the server, kept only for old clients.
- **Win_Sspi** — Windows trusted authentication via SSPI (NTLM/Kerberos): the OS identity is used, no password prompt (see [`doc/README.trusted_authentication`](https://github.com/FirebirdSQL/firebird/blob/master/doc/README.trusted_authentication)).

```mermaid
sequenceDiagram
    participant C as Client
    participant S as Server (Y-valve)
    participant P as Auth plugin (Srp256)
    participant DB as Security database (security6.fdb)

    C->>S: connect, offering AuthClient plugin list
    S->>P: hand off to first mutually-supported plugin
    P->>DB: look up salt + verifier for the user (no password stored)
    P-->>C: SRP challenge (salt, server public key)
    C-->>P: SRP proof (password never sent)
    P->>P: verify proof, derive shared session key K
    P-->>S: authenticated identity (+ K for wire crypt)
```

_Figure 2: Firebird authentication flow — a plugin verifies the user against the security database and yields the wire-encryption key_

**The security database.** User credentials live in a separate database (`security6.fdb` in Firebird 6), managed by the `Srp` user manager. Since Firebird 3 it ships **with no predefined users** — there is no built-in SYSDBA with a known password ([`doc/README.security_database.txt`](https://github.com/FirebirdSQL/firebird/blob/master/doc/README.security_database.txt)); the installer or an embedded `CREATE USER` establishes the first administrator. A database can even use its own per-database security database.

**Identity mapping.** `CREATE [GLOBAL] MAPPING` maps external identities (a Windows/Kerberos principal from `Win_Sspi`, a user from another database, a group) onto Firebird users and roles — the federation mechanism that lets OS or domain identities become database identities.

**Embedded mode has no authentication** at all (client and engine share an address space, so any check is theatre) — but *authorization is still enforced*, a subtlety covered in the [embedded comparison](embedded-architecture-comparison.md#firebird-embedded-a-full-engine-in-your-process).

## Firebird wire encryption

Once authenticated, the client and server can encrypt the connection using the SRP **session key** as the symmetric key — no certificates, no TLS stack. Configuration: `WireCrypt` (default `Enabled`) and `WireCryptPlugin = ChaCha64, ChaCha, Arc4`. The plugins (`src/plugins/crypt/`):

- **ChaCha64 / ChaCha** — the modern stream cipher (preferred); stretches the session key with SHA-256.
- **Arc4** — RC4, using the 20-byte session key directly (legacy).

The mechanics — the `op_crypt` packet, why encryption begins right after authentication, and why the cipher's strength rests on the SRP exchange — are in the [wire-protocol document](firebird-wire-protocol.md#wire-encryption-from-the-session-key-to-the-cipher). Verified live on this server: a client that authenticated with `Srp256` was running `ChaCha64` wire encryption (`MON$ATTACHMENTS.MON$AUTH_METHOD = 'Srp256'`, `MON$WIRE_CRYPT_PLUGIN = 'ChaCha64'`). `WireCrypt = Required` refuses any unencrypted connection.

## Firebird at-rest (database) encryption

Firebird encrypts the database **at the page level** through two cooperating plugins (`examples/dbcrypt/` is the reference implementation):

- A **DbCrypt** plugin (`IDbCryptPlugin`) that encrypts/decrypts each page as it moves between cache and disk.
- A **KeyHolder** plugin (`IKeyHolderPlugin`) that supplies the key. The key is deliberately **never stored in the database** — the key holder fetches it from a file, a callback, a hardware module, or the client at attach time.

```mermaid
flowchart LR
    subgraph ENG[Engine]
        CACHE[Page cache<br/>plaintext pages]
        DBC[DbCrypt plugin<br/>encrypt/decrypt page]
        KH[KeyHolder plugin<br/>supplies key, never on disk]
    end
    CACHE <-->|page| DBC
    KH -->|key| DBC
    DBC <-->|ciphertext pages| DISK[("encrypted .fdb<br/>hdr_crypt_plugin set,<br/>hdr_encrypted flag,<br/>pages carry pag_crypt")]
```

_Figure 3: Firebird at-rest encryption — pages are encrypted between cache and disk; the key comes from a separate KeyHolder plugin and is never written to the file_

Encryption is turned on with DDL and proceeds page by page in the background:

```sql
ALTER DATABASE ENCRYPT WITH DbCrypt KEY "myKey";   -- start encrypting
ALTER DATABASE DECRYPT;                             -- reverse it
```

The header page records the plugin name (`hdr_crypt_plugin`), the `hdr_encrypted` flag and an in-progress marker (`hdr_crypt_process`); each data-bearing page is flagged `pag_crypt` (see the [on-disk structure document](on-disk-structure.md#the-page-types)). Because the key lives outside the file, a stolen `.fdb` is useless without the key holder — and reading the crypt configuration itself requires the `GET_DBCRYPT_INFO` system privilege.

## Firebird authorization

Authorization is standard SQL plus two Firebird refinements:

- **Object privileges** — `GRANT SELECT/INSERT/UPDATE/DELETE/REFERENCES/EXECUTE ... TO ...` on tables, views, procedures, etc., with `WITH GRANT OPTION`.
- **Roles** — `CREATE ROLE`, `GRANT role TO user`; a user activates a role at connect time. The built-in `RDB$ADMIN` role confers administrative rights.
- **System privileges** (Firebird 4+) — fine-grained capabilities that used to be all-or-nothing under SYSDBA, now grantable to roles individually. The full set (`src/jrd/SystemPrivileges.h`): `USER_MANAGEMENT`, `READ_RAW_PAGES`, `CREATE_USER_TYPES`, `USE_NBACKUP_UTILITY`, `CHANGE_SHUTDOWN_MODE`, `TRACE_ANY_ATTACHMENT`, `MONITOR_ANY_ATTACHMENT`, `ACCESS_SHUTDOWN_DATABASE`, `CREATE_DATABASE`, `DROP_DATABASE`, `USE_GBAK_UTILITY`, `USE_GSTAT_UTILITY`, `USE_GFIX_UTILITY`, `IGNORE_DB_TRIGGERS`, `CHANGE_HEADER_SETTINGS`, `SELECT_ANY_OBJECT_IN_DATABASE`, `ACCESS_ANY_OBJECT_IN_DATABASE`, `MODIFY_ANY_OBJECT_IN_DATABASE`, `CHANGE_MAPPING_RULES`, `USE_GRANTED_BY_CLAUSE`, `GRANT_REVOKE_ON_ANY_OBJECT`, `GRANT_REVOKE_ANY_DDL_RIGHT`, `CREATE_PRIVILEGED_ROLES`, `GET_DBCRYPT_INFO`, `MODIFY_EXT_CONN_POOL`, `REPLICATE_INTO_DATABASE`, `PROFILE_ANY_ATTACHMENT`.

The `SELECT_ANY_OBJECT_IN_DATABASE`-style privileges and grantable roles let you build a least-privilege operator (e.g. a monitoring account that can read `MON$` and run `gstat` but touch no data) without handing out full SYSDBA — a meaningful hardening step.

## Setup (validated walk-through)

The steps below were run against a live Firebird 6 server; the observations are real.

**1. Create the first administrator** (embedded, no auth required, but must be SYSDBA to write the security database):

```sh
isql -user SYSDBA employee
SQL> CREATE USER SYSDBA PASSWORD 'a-strong-password';   -- first-time init
```

**2. Create users** (the server-side `UserManager` is `Srp`):

```sql
CREATE USER app_user PASSWORD 'secret' USING PLUGIN Srp;
```

Verified: `SEC$USERS` then reports `SEC$PLUGIN = Srp` for the new user.

**3. Roles, object and system privileges:**

```sql
CREATE ROLE gstat_role SET SYSTEM PRIVILEGES TO USE_GSTAT_UTILITY;  -- FB4+
GRANT gstat_role TO app_user;
GRANT SELECT ON some_table TO app_user;
```

Verified: `RDB$ROLES.RDB$SYSTEM_PRIVILEGES` for `gstat_role` was the bitmask `0010000000000000` — the single `USE_GSTAT_UTILITY` bit, confirming the privilege was recorded (this is exactly the privilege whose absence blocked `gstat -a` in the [on-disk-structure walk-through](on-disk-structure.md#inspecting-the-structure-validated-with-gstat)).

**4. Require wire encryption** in `firebird.conf`:

```
AuthServer = Srp256
WireCrypt = Required
WireCryptPlugin = ChaCha64, ChaCha
```

Verified on a live attachment: `MON$ATTACHMENTS` reported `MON$AUTH_METHOD = Srp256`, `MON$WIRE_CRYPT_PLUGIN = ChaCha64`.

**5. Map an external identity** (e.g. a Windows domain group to a role):

```sql
CREATE MAPPING win_admins USING PLUGIN Win_Sspi FROM GROUP "DOMAIN\DBAs" TO ROLE rdb$admin;
```

**6. Enable at-rest encryption** (requires a DbCrypt + KeyHolder plugin installed and configured; `examples/dbcrypt/` is the template):

```sql
ALTER DATABASE ENCRYPT WITH DbCrypt KEY "myKey";
```

## Comparison: PostgreSQL, MySQL, SQLite

```mermaid
flowchart TB
    subgraph FB[Firebird]
        FBa["auth: SRP plugins (PAKE)"] --> FBw["wire: native, keyed by SRP"] --> FBr["at-rest: DbCrypt plugin (page-level)"]
    end
    subgraph PG[PostgreSQL]
        PGa["auth: pg_hba.conf methods<br/>(scram-sha-256, cert, gss, ldap, peer)"] --> PGw["wire: TLS"] --> PGr["at-rest: none native<br/>(pgcrypto / filesystem / forks)"]
    end
    subgraph MY[MySQL]
        MYa["auth: plugins<br/>(caching_sha2_password, PAM, LDAP)"] --> MYw["wire: TLS"] --> MYr["at-rest: InnoDB TDE + keyring"]
    end
    subgraph SL[SQLite]
        SLa["auth: none (filesystem)"] --> SLw["wire: none (in-process)"] --> SLr["at-rest: none native<br/>(SEE / SQLCipher)"]
    end
```

_Figure 4: Where each system places its security mechanisms — note only Firebird keys wire encryption from authentication, and only Firebird and MySQL ship native at-rest encryption_

| Layer | **Firebird** | **PostgreSQL** | **MySQL** | **SQLite** |
|---|---|---|---|---|
| Auth mechanism | **SRP-6a** (PAKE), pluggable | [SCRAM-SHA-256](https://www.postgresql.org/docs/current/auth-methods.html), cert, GSS, LDAP, peer — via `pg_hba.conf` | [caching_sha2_password](https://dev.mysql.com/doc/refman/8.4/en/pluggable-authentication.html) (default), PAM, LDAP — pluggable | **None** (filesystem permissions) |
| Password on wire | Never (PAKE) | Never (SCRAM) | Never on fast path; else needs TLS/RSA | N/A |
| Auth yields session key? | **Yes** (used for wire crypt) | No | No | N/A |
| Credential store | `security6.fdb` (no default users) | `pg_authid` in the catalog | `mysql.user` table | N/A |
| External identity mapping | `CREATE MAPPING` (SSPI/Kerberos/cross-db) | `pg_ident.conf`, GSS/LDAP | PAM/LDAP plugins, proxy users | N/A |
| Wire encryption | **Protocol-native**, keyed by SRP (ChaCha/Arc4) | [TLS](https://www.postgresql.org/docs/current/ssl-tcp.html) | [TLS](https://dev.mysql.com/doc/refman/8.4/en/encrypted-connections.html) | N/A (in-process) |
| At-rest encryption | **Page-level** DbCrypt + KeyHolder plugins | [None native](https://www.postgresql.org/docs/current/encryption-options.html) (pgcrypto column-level; TDE in forks) | [InnoDB TDE](https://dev.mysql.com/doc/refman/8.4/en/innodb-data-encryption.html) + keyring | None native ([SEE](https://sqlite.org/see/doc/trunk/www/readme.wiki) / [SQLCipher](https://www.zetetic.net/sqlcipher/)) |
| Key management | External KeyHolder plugin (key never in DB) | External (pgcrypto keys app-managed) | Keyring plugins (file/KMS/HSM) | Passphrase / app-managed |
| Authorization | GRANT + roles + **fine-grained system privileges** | GRANT + roles + [row-level security](https://www.postgresql.org/docs/current/ddl-priv.html) | GRANT + [roles (8.0)](https://dev.mysql.com/doc/refman/8.4/en/access-control.html) | **None** |
| Superuser model | SYSDBA / owner / `RDB$ADMIN`; not required to exist | `postgres` superuser; `NOLOGIN` roles | `root` + `SUPER`/dynamic privileges | N/A |

## Discussion

**Firebird couples authentication and encryption; everyone else keeps them separate.** Because SRP is a PAKE, logging in *produces* a shared secret, and Firebird builds its wire cipher directly on it — so an authenticated connection is an encrypted connection with no certificate infrastructure. PostgreSQL and MySQL keep the two orthogonal: SCRAM / caching_sha2_password prove identity, and TLS (a separate, certificate-based stack) provides confidentiality. Each approach has a clear trade-off. Firebird gets encryption "for free" the instant you authenticate, with no CA to run — but its cipher strength is bounded by the SRP exchange (the fixed 1024-bit group, historically the SHA-1 proof that motivated `Srp256`), and it maintains its own crypto plugins instead of inheriting a hardened TLS library. PostgreSQL and MySQL pay TLS's operational cost but gain its maturity, its independence from the auth method, and features like channel binding and certificate-based client auth.

**At-rest encryption sorts the four cleanly.** Firebird and MySQL ship **native, transparent** encryption (Firebird page-level via DbCrypt/KeyHolder; MySQL InnoDB tablespace TDE via keyring) where the key lives outside the data and a stolen file is inert. PostgreSQL has historically left full-database TDE to filesystem encryption or commercial forks, offering only column-level `pgcrypto` in core. SQLite has nothing native — encryption is the domain of the commercial SEE extension or third-party SQLCipher. In all cases the hard part is the same: key management, which every serious implementation pushes to an external holder (Firebird's KeyHolder plugin, MySQL's keyring, an HSM/KMS).

**Authorization has converged, with Firebird's system privileges a notable refinement.** All three server databases have SQL `GRANT`/roles; PostgreSQL adds row-level security, MySQL added roles in 8.0, and Firebird 4 broke the monolithic SYSDBA into individually grantable **system privileges** — letting you build least-privilege operator roles (backup-only, monitor-only) without handing over the keys to the kingdom. SQLite, true to its serverless design, has no authorization layer at all: access control is the file system's job (see the [embedded comparison](embedded-architecture-comparison.md)).

## Hands-on: samples, tests and debugging

### C++ sample — [`samples/cpp/security.cpp`](samples/cpp/security.cpp)

Three of the [four layers](#the-four-layers), observed and exercised from client code against a scratch database. The sample reads its *own* attachment's `MON$ATTACHMENTS` row (layers 1+2 as the server recorded them), lists `SEC$USERS` (the virtual view over `security6.fdb`), then builds the least-privilege scenario of the [authorization section](#firebird-authorization): a temporary user plus a role carrying the `MONITOR_ANY_ATTACHMENT` [system privilege](#firebird-authorization), connecting as that user first *without* and then *with* the role (`isc_dpb_sql_role_name` in the DPB). It ends with a deliberately failed login and drops everything it created.

```sh
cmake -B build samples && cmake --build build
./build/security                 # uses inet://localhost//tmp/fbhandson/security.fdb
```

Verified output:

```text
admin attachment:      user=SYSDBA auth=Srp256 wirecrypt=ChaCha64 protocol=TCPv4 role=NONE

SEC$USERS (the security database, through the virtual view):
    USER             PLUGIN   ADMIN
    HANDSON_USER     Srp      FALSE
    SYSDBA           Srp      TRUE

admin sees 1 user attachments in MON$ATTACHMENTS
user, no role:         user=HANDSON_USER auth=Srp256 wirecrypt=ChaCha64 protocol=TCPv4 role=NONE
  -> sees 1 attachment(s): only its own
user + role:           user=HANDSON_USER auth=Srp256 wirecrypt=ChaCha64 protocol=TCPv4 role=HANDSON_MONITOR
  -> sees 2 attachments: MONITOR_ANY_ATTACHMENT at work

failed login (wrong password) produces:
    Your user name and password are not defined. Ask your database administrator to set up a Firebird login.

temporary user and role dropped. done.
```

The same user sees 1 attachment without the role and 2 with it — one grantable system privilege visibly changing what `MON$` exposes. Two engine behaviours surfaced while writing this: **user management is deferred work executed at commit** — `GRANT ... TO USER` fails with "record not found for user" if the `CREATE USER` hasn't been fully committed first, and a `DROP USER` of a missing user reports its error at `COMMIT`, not at execute; and on this Firebird 6 snapshot, continuing to use a transaction after a `COMMIT RETAINING` that performed `CREATE USER` **crashed the server** (guardian restart, `terminated abnormally (-1)` in `firebird.log`) — reproduced twice, so the sample gives every user-management batch its own transaction and a full commit.

### fb-cpp sample — [`samples/fb-cpp/security.cpp`](samples/fb-cpp/security.cpp)

The same four steps through [fb-cpp](https://github.com/asfernandes/fb-cpp) (vendored at [`extern/fb-cpp`](extern/fb-cpp)), the modern C++20 wrapper over the OO API, under its own user/role names (`FBCPP_USER`, `FBCPP_MONITOR`) so both twins can run side by side. The instructive diffs sit at the two DPB touchpoints: the role travels as `AttachmentOptions().setUserName(...).setPassword(...).setRole("FBCPP_MONITOR")` instead of a hand-inserted `isc_dpb_sql_role_name`, and the wrong password surfaces as a typed `DatabaseException` whose `getErrorCode()` is the first gds code rather than a status vector to format. The engine rules are unchanged — user management is still deferred work executed at commit, so the twin keeps the one-transaction-per-DDL-batch, full-commit discipline the OO-API sample adopted after the `COMMIT RETAINING` crash described above.

```sh
cmake -B build samples && cmake --build build   # needs libboost-dev + libboost-filesystem-dev
./build/fbcpp_security
```

Verified: same layer-by-layer story — `auth=Srp256 wirecrypt=ChaCha64 protocol=TCPv4` on every attachment, `FBCPP_USER`/`Srp`/`FALSE` in `SEC$USERS`, 1 visible attachment without the role and 2 with it — and the failed login carrying the typed code the OO-API output only implies: `gds 335544472 (isc_login)` above the familiar "Your user name and password are not defined" line.

### JavaScript sample — [`samples/nodejs/security.js`](samples/nodejs/security.js)

The read-only observations through the pure-JS driver (`cd samples/nodejs && node security.js`), and the point is that layers 1 and 2 are here implemented a second time, in JavaScript. Verified output (first line, node-firebird 2.27):

```text
who am I : user=SYSDBA auth=Srp256 wirecrypt=ChaCha64 protocol=TCPv4
```

Same server, same user, same `Srp256` authentication and the same `ChaCha64` wire encryption fbclient negotiated — from a driver that loads no fbclient at all (the 2.11 release ended up on `Arc4` here). The cipher is still chosen by the *client's* plugin preference order, exactly the negotiation described in the [wire-protocol document](firebird-wire-protocol.md#wire-encryption-from-the-session-key-to-the-cipher); the Java and C# twins below show that client-dependence live, with `ChaCha` and `Arc4`. The failed login arrives as one flattened message, `Your user name and password are not defined. Ask your database administrator to set up a Firebird login. (gdscode 335544472)` (`isc_login`) — the same error chain the C++ status vector carries structured.

### Rust sample — [`samples/rust/src/bin/security.rs`](samples/rust/src/bin/security.rs)

The full four-step scenario through [rsfbclient](https://github.com/fernandobatels/rsfbclient), Rust's Firebird client (`cd samples/rust && cargo run --bin security`) — and where the JavaScript twin stops at read-only observations, this one repeats the whole least-privilege experiment. The role travels through the connection builder's `.role("HANDSON_MONITOR")` (the DPB `isc_dpb_sql_role_name`, one method call like fb-cpp's `setRole`), and because the sample uses the native backend, the wire is fbclient's — `ChaCha64`, not the `Arc4` the pure-JS driver negotiates. `SEC$ADMIN` arrives as a genuine Rust `bool` (the output prints `false`/`true` where the C++ sample renders `FALSE`/`TRUE`), and the deferred-at-commit user management the OO-API section documents dictates the sample's structure: every `CREATE`/`DROP USER` batch runs in its own `SimpleTransaction` with a full commit, and the idempotent cleanup must commit-and-ignore rather than execute-and-ignore, since `DROP USER` of a missing user only fails at `COMMIT`.

Verified: the same layer-by-layer story — `auth=Srp256 wirecrypt=ChaCha64 protocol=TCPv4` on the admin and both `HANDSON_USER` attachments, `HANDSON_USER`/`Srp`/`false` in `SEC$USERS`, 1 visible attachment without the role and 2 with it under `role=HANDSON_MONITOR` — and the failed login flattened into `sql error -902: Your user name and password are not defined. Ask your database administrator to set up a Firebird login.`, the SQLCODE-first rendering of the same `isc_login` chain.

### Free Pascal sample — [`samples/fpc/security.pas`](samples/fpc/security.pas)

The full four-step scenario through [fbintf](https://github.com/MWASoftware/fbintf) (vendored at [`extern/fbintf`](extern/fbintf)), MWA Software's Firebird Pascal API — the layer under IBX — driving the same libfbclient as the C++ samples behind COM-style reference-counted interfaces (`make -C samples/fpc bin/security && samples/fpc/bin/security`). The DPB sits exactly between the OO-API sample's hand-built buffer and the builder methods above: `FirebirdAPI.AllocateDPB` takes the same `isc_dpb_user_name` / `isc_dpb_password` / `isc_dpb_sql_role_name` constants, but as typed `Add(...).AsString` entries, and the role-carrying attachment is just `FirebirdAPI.OpenDatabase(conn, dpb)`. Deferred-at-commit user management dictates the same structure as the other twins: each `CREATE`/`DROP USER` batch runs in its own transaction with a full commit, and the idempotent cleanup must commit-and-rollback-on-failure, since `DROP USER` of a missing user only errors at `COMMIT`. The wrong password surfaces as `EIBInterBaseError` with the gds code in `IBErrorCode`.

Verified: the same layer-by-layer story — `auth=Srp256 wirecrypt=ChaCha64 protocol=TCPv4` on the admin and both `HANDSON_USER` attachments, `HANDSON_USER`/`Srp`/`false` in `SEC$USERS`, 1 visible attachment without the role and 2 with `role=HANDSON_MONITOR` — and the failed login raising `gds 335544472` with `Your user name and password are not defined. Ask your database administrator to set up a Firebird login`, fbintf's rendering delta being an `Engine Code: 335544472` line prefixed above the message.

### Python sample — [`samples/python/security.py`](samples/python/security.py)

The full four-step scenario through [firebird-driver](https://github.com/FirebirdSQL/python3-driver), the FirebirdSQL project's own Python driver over libfbclient's OO API (`python3 samples/python/security.py`), under its own names (`PY_USER`, `PY_MONITOR`) so it can run beside the other twins. The role is one keyword argument — `connect(dsn, user=..., password=..., role="PY_MONITOR")` writes the `isc_dpb_sql_role_name` the OO-API sample inserts by hand — and because the driver is fbclient-based the wire is fbclient's `ChaCha64`. The deferred-at-commit user management dictates the same structure as every other twin: `CREATE USER` is committed on its own before the role is granted, and the idempotent cleanup is execute-commit-and-rollback-on-failure, since `DROP USER` of a missing user only fails at `COMMIT`. The wrong password surfaces as a `DatabaseError` whose `sqlcode` and `gds_codes` carry the structured chain beside the text.

Verified output:

```text
admin attachment:      user=SYSDBA auth=Srp256 wirecrypt=ChaCha64 protocol=TCPv4 role=NONE

SEC$USERS (the security database, through the virtual view):
    USER             PLUGIN   ADMIN
    PY_USER          Srp      False
    SYSDBA           Srp      True

admin sees 1 user attachments in MON$ATTACHMENTS
user, no role:         user=PY_USER auth=Srp256 wirecrypt=ChaCha64 protocol=TCPv4 role=NONE
  -> sees 1 attachment(s): only its own
user + role:           user=PY_USER auth=Srp256 wirecrypt=ChaCha64 protocol=TCPv4 role=PY_MONITOR
  -> sees 2 attachments: MONITOR_ANY_ATTACHMENT at work

failed login (wrong password) produces:
    sqlcode -902 / gds (335544472,)
    Your user name and password are not defined. Ask your database administrator to set up a Firebird login.

temporary user and role dropped. done.
```

`SEC$ADMIN` arrives as a Python `bool` (`False`/`True`), and the failed login shows in one line what the Rust twin flattens and the fb-cpp twin types: SQLCODE `-902` and gds `335544472` (`isc_login`).

### Go sample — [`samples/go/security/main.go`](samples/go/security/main.go)

The same four steps through [firebirdsql](https://github.com/nakagami/firebirdsql), a pure-Go implementation of the wire protocol behind `database/sql` (`cd samples/go && go run ./security`), under its own names (`GO_USER`, `GO_MONITOR`). Because the driver implements layers 1 and 2 itself — its own Srp256 client proof and its own ChaCha64 — the attachment can be checked from *both* ends: the server's `MON$ATTACHMENTS` row and the client's own negotiated cipher and protocol, reached through `sql.Conn.Raw` (`WireCipher()`, `ProtocolVersion()`). Like node-firebird 2.27's, the pure-Go wire is `ChaCha64`, here over protocol 19. The role is a DSN parameter (`?role=GO_MONITOR`), written as the same `isc_dpb_sql_role_name`; user management still runs in explicit transactions with full commits, because the driver's autocommit mode commits *retaining*. The wrong password comes back as a structured `*firebirdsql.FbError` whose `SQLCode`, `SQLState` and `GDSCodes` carry the chain beside the text.

Verified output:

```text
admin attachment:      user=SYSDBA auth=Srp256 wirecrypt=ChaCha64 protocol=TCPv4 role=NONE  (client: ChaCha64/p19)

SEC$USERS (the security database, through the virtual view):
    USER             PLUGIN   ADMIN
    GO_USER          Srp      false
    SYSDBA           Srp      true

admin sees 1 user attachments in MON$ATTACHMENTS
user, no role:         user=GO_USER auth=Srp256 wirecrypt=ChaCha64 protocol=TCPv4 role=NONE  (client: ChaCha64/p19)
  -> sees 1 attachment(s): only its own
user + role:           user=GO_USER auth=Srp256 wirecrypt=ChaCha64 protocol=TCPv4 role=GO_MONITOR  (client: ChaCha64/p19)
  -> sees 2 attachments: MONITOR_ANY_ATTACHMENT at work

failed login (wrong password) produces:
    sqlcode -902 / sqlstate 28000 / gds [335544472]
    Your user name and password are not defined. Ask your database administrator to set up a Firebird login.

temporary user and role dropped. done.
```

### Java sample — [`samples/java/src/main/java/fbsamples/Security.java`](samples/java/src/main/java/fbsamples/Security.java)

The same four steps through [Jaybird](https://github.com/FirebirdSQL/jaybird), the FirebirdSQL project's JDBC driver, on its default pure-Java wire protocol (`cd samples/java && mvn -q compile exec:exec -Dsample=Security`), under its own names (`JAVA_USER`, `JAVA_MONITOR`). Like the Go and JavaScript drivers, Jaybird implements layers 1 and 2 itself — its own Srp256 client proof and its own wire encryption — and the server's record shows the client's choice once more: Jaybird ships only the `ChaCha` (ChaCha20 with a 32-bit counter) and `Arc4` plugins, so `MON$WIRE_CRYPT_PLUGIN` reads **`ChaCha`** where fbclient, the pure-Go driver and node-firebird 2.27 negotiate `ChaCha64`. The role is the `roleName` connection property (written as `isc_dpb_sql_role_name`), and the user management runs in explicit transactions, one full `commit()` per DDL batch. The idempotent cleanup checks `SEC$USERS` / `RDB$ROLES` first, because a `DROP USER` of a missing user fails only at `COMMIT`, and Jaybird then also logs a `WARNING` about the transaction being stuck in the `COMMITTING` state. The wrong password surfaces as a typed `SQLInvalidAuthorizationSpecException` (the JDBC subclass for SQLSTATE class 28) with gds `335544472` as `getErrorCode()`.

Verified output:

```text
admin attachment:      user=SYSDBA auth=Srp256 wirecrypt=ChaCha protocol=TCPv4 role=NONE

SEC$USERS (the security database, through the virtual view):
    USER             PLUGIN   ADMIN
    JAVA_USER        Srp      false
    SYSDBA           Srp      true

admin sees 1 user attachments in MON$ATTACHMENTS
user, no role:         user=JAVA_USER auth=Srp256 wirecrypt=ChaCha protocol=TCPv4 role=NONE
  -> sees 1 attachment(s): only its own
user + role:           user=JAVA_USER auth=Srp256 wirecrypt=ChaCha protocol=TCPv4 role=JAVA_MONITOR
  -> sees 2 attachments: MONITOR_ANY_ATTACHMENT at work

failed login (wrong password) produces:
    SQLState 28000 / gds 335544472 (SQLInvalidAuthorizationSpecException)
    Your user name and password are not defined. Ask your database administrator to set up a Firebird login. [SQLState:28000, ISC error code:335544472]

temporary user and role dropped. done.
```

### C# sample — [`samples/csharp/Samples/Security.cs`](samples/csharp/Samples/Security.cs)

The same four steps through [FirebirdClient](https://github.com/FirebirdSQL/NETProvider) (`FirebirdSql.Data.FirebirdClient`), the FirebirdSQL project's ADO.NET provider, on its default managed (pure C#) wire protocol (`cd samples/csharp && dotnet run -- Security`), under its own names (`CS_USER`, `CS_MONITOR`). Like Jaybird and the Go and JavaScript drivers, the provider implements layers 1 and 2 itself: its own Srp256 client proof and its own wire encryption, switched by the connection string's `WireCrypt` (`Disabled` / `Enabled` / `Required`). The cipher is the client's choice once more. FirebirdClient 10.3.4 ships only an `Arc4` plugin, so `MON$WIRE_CRYPT_PLUGIN` reads **`Arc4`**, as with node-firebird, where fbclient and the pure-Go driver negotiate `ChaCha64` and Jaybird `ChaCha`. The role is the builder's `Role` property (written as `isc_dpb_sql_role_name`). Each DDL statement runs without an explicit transaction, so the provider commits it at once, and that full commit is the point at which user management (deferred work) runs. As in the Java twin, the cleanup checks `SEC$USERS` / `RDB$ROLES` first, because a `DROP USER` of a missing user fails only at commit. The wrong password is a plain `FbException` (ADO.NET has no SQLSTATE-class subtypes like JDBC's `SQLInvalidAuthorizationSpecException`) with `SQLSTATE` 28000, gds 335544472 in `ErrorCode`, and the two-entry status vector in `Errors`.

Verified output:

```text
admin attachment:      user=SYSDBA auth=Srp256 wirecrypt=Arc4 protocol=TCPv4 role=NONE

SEC$USERS (the security database, through the virtual view):
    USER             PLUGIN   ADMIN
    CS_USER          Srp      False
    SYSDBA           Srp      True

admin sees 1 user attachments in MON$ATTACHMENTS
user, no role:         user=CS_USER auth=Srp256 wirecrypt=Arc4 protocol=TCPv4 role=NONE
  -> sees 1 attachment(s): only its own
user + role:           user=CS_USER auth=Srp256 wirecrypt=Arc4 protocol=TCPv4 role=CS_MONITOR
  -> sees 2 attachments: MONITOR_ANY_ATTACHMENT at work

failed login (wrong password) produces:
    SQLSTATE 28000 / gds 335544472 (FbException, 2 status entries)
    Your user name and password are not defined. Ask your database administrator to set up a Firebird login.

temporary user and role dropped. done.
```

### Things to try

- Grant `HANDSON_MONITOR` more bits — `set system privileges to MONITOR_ANY_ATTACHMENT, USE_GSTAT_UTILITY` — and re-run the doc's `fbsvcmgr ... action_db_stats` as `HANDSON_USER`: the [services-api document's layer-2 rejection](services-api.md#authorization-two-independent-layers) turns into success.
- In `security.js`, pass `pluginName: Firebird.AUTH_PLUGIN_SRP` and watch `MON$AUTH_METHOD` change to `Srp` — a SHA-1 proof accepted because the server's `AuthClient`/`AuthServer` lists still allow it (the downgrade caveat of the wire document).
- Query `MON$ATTACHMENTS` as `HANDSON_USER` *while* `security.js` runs as SYSDBA: still invisible without the role — the filter is server-side (`Monitoring.cpp`), not driver-side.
- Change the C++ sample to `USING PLUGIN Legacy_UserManager` and watch it fail: the shipped `UserManager = Srp` is the only store `CREATE USER` may write to.

### Debugging this in C++ (gdb)

Server-side breakpoints on the functions this document names (verified in the vendored tree; use a [debug server](debugging-firebird.md) — authentication never happens in embedded mode, so the SRP breakpoints only make sense attached to a real server):

```gdb
break SrpServer::authenticate    # src/auth/SecureRemotePassword/server/SrpServer.cpp:262 — salt/verifier lookup, both SRP phases
break Mapping::mapUser           # src/jrd/Mapping.cpp:1454 — auth block → effective user + trusted role
break Attachment::locksmith      # src/jrd/Attachment.cpp:265 — every system-privilege test
break Monitoring.cpp:486         # the MONITOR_ANY_ATTACHMENT check behind the sample's 1-vs-2 rows
```

`SrpServer::authenticate` fires twice per login — once for the challenge (it fetches the salt and verifier and generates `B`), once for the proof check — and on the wrong-password run the second visit is where the chain ends: the proofs differ, the plugin reports failure, and the remote server raises `isc_login` (`src/remote/server/server.cpp:845`), which is precisely the message both samples printed. `Attachment::locksmith` with `sp = MONITOR_ANY_ATTACHMENT` is the sample's punchline in one frame: called from the monitoring snapshot code at `Monitoring.cpp:486`, it returns `false` for the role-less attachment (so `enumerate()` is filtered to the user's own sessions) and `true` once the role is active — step from there and you watch the second attachment appear in the snapshot.

## Further research

**Firebird**

- [`doc/README.security_database.txt`](https://github.com/FirebirdSQL/firebird/blob/master/doc/README.security_database.txt) — the security database and first-user bootstrap.
- [`doc/README.trusted_authentication`](https://github.com/FirebirdSQL/firebird/blob/master/doc/README.trusted_authentication) — Windows SSPI trusted auth and mapping.
- [`examples/dbcrypt/`](https://github.com/FirebirdSQL/firebird/tree/master/examples/dbcrypt) — reference DbCrypt + KeyHolder plugins.
- [`src/jrd/SystemPrivileges.h`](https://github.com/FirebirdSQL/firebird/blob/master/src/jrd/SystemPrivileges.h) — the full system-privilege list; [`src/auth/`](https://github.com/FirebirdSQL/firebird/tree/master/src/auth) — the auth plugins.
- The [wire-protocol document](firebird-wire-protocol.md) for the SRP handshake and `op_crypt` details, and [SRP RFC 2945](https://www.rfc-editor.org/rfc/rfc2945).

**PostgreSQL**

- [Authentication methods](https://www.postgresql.org/docs/current/auth-methods.html), [Client authentication](https://www.postgresql.org/docs/current/client-authentication.html), [Securing TCP/IP with TLS](https://www.postgresql.org/docs/current/ssl-tcp.html), [Encryption options](https://www.postgresql.org/docs/current/encryption-options.html), [Privileges](https://www.postgresql.org/docs/current/ddl-priv.html).

**MySQL**

- [Pluggable authentication](https://dev.mysql.com/doc/refman/8.4/en/pluggable-authentication.html), [Encrypted connections](https://dev.mysql.com/doc/refman/8.4/en/encrypted-connections.html), [InnoDB data-at-rest encryption](https://dev.mysql.com/doc/refman/8.4/en/innodb-data-encryption.html), [Access control](https://dev.mysql.com/doc/refman/8.4/en/access-control.html); MariaDB's [authentication plugins](https://mariadb.com/kb/en/authentication-plugins/).

**SQLite**

- [Security](https://sqlite.org/security.html), the [SQLite Encryption Extension (SEE)](https://sqlite.org/see/doc/trunk/www/readme.wiki), and third-party [SQLCipher](https://www.zetetic.net/sqlcipher/).

**Standards**

- [RFC 2945 (SRP)](https://www.rfc-editor.org/rfc/rfc2945), [RFC 8446 (TLS 1.3)](https://www.rfc-editor.org/rfc/rfc8446), [FIPS 197 (AES)](https://csrc.nist.gov/pubs/fips/197/final).
