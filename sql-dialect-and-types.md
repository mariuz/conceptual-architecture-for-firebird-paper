# SQL Dialect and Data Types

Every relational database speaks a variant of SQL and offers a set of data types, and the differences between them decide how portable an application is and how faithfully it can model a domain. This document describes Firebird 6's SQL dialect and type system — grounded in the vendored source (`src/common/dsc.h`, the `doc/sql.extensions/` reference set) and verified with a live server — and compares them with PostgreSQL, MySQL and SQLite.

It is a companion to the [main paper](README.md) and the other comparison documents; it pairs naturally with the [on-disk-structure document](on-disk-structure.md) (how these types are stored) and the [architecture comparison](architecture-comparison.md) (the engines behind them).

**Table of Contents**

* [Two questions: which SQL, and how strict about types](#two-questions-which-sql-and-how-strict-about-types)
* [Firebird SQL dialects](#firebird-sql-dialects)
* [Firebird's type system](#firebirds-type-system)
* [Firebird data types in depth](#firebird-data-types-in-depth)
* [Procedural SQL and other language features](#procedural-sql-and-other-language-features)
* [RETURNING: what a DML statement answers](#returning-what-a-dml-statement-answers)
* [Data type mapping across the four systems](#data-type-mapping-across-the-four-systems)
* [Typing philosophy: strict vs dynamic](#typing-philosophy-strict-vs-dynamic)
* [Discussion](#discussion)
* [Further research](#further-research)

## Two questions: which SQL, and how strict about types

A SQL comparison really has two axes. First, **which dialect** — how close is the grammar to the ISO SQL standard, and what proprietary extensions does it add? All four systems target the standard (SQL:2016/2023) and all four extend it, but they diverge on strictness and on which features they implement. Second, **how strict is the type system** — does the database enforce a column's declared type on every value (static/strong typing), or does it store whatever you give it and coerce on use (dynamic typing)? Firebird, PostgreSQL and MySQL are statically typed; SQLite is famously dynamic. These two axes structure the rest of the document.

## Firebird SQL dialects

Firebird has a concept none of the others share: an explicit **SQL dialect** number (1, 2, 3), a compatibility mechanism inherited from the InterBase transition. It is recorded per database (`hdr_flags` `hdr_SQL_dialect_3`, see the [on-disk structure](on-disk-structure.md)) and selectable per client connection:

- **Dialect 1** — legacy InterBase behaviour: `"double quotes"` mean string literals, `DATE` includes a time component, exact-numeric precision is limited, and identifiers are case-insensitive and cannot be delimited.
- **Dialect 2** — a client-only diagnostic mode that flags constructs whose meaning differs between 1 and 3.
- **Dialect 3** — the modern, standard-conforming dialect and the only one to use for new work: `"double quotes"` are **delimited identifiers** (per the SQL standard), `'single quotes'` are strings, `DATE`/`TIME`/`TIMESTAMP` are distinct types, and `DECIMAL`/`NUMERIC` keep full precision. Verified live: a Firebird 6 database created with defaults reports `MON$SQL_DIALECT = 3`.

The dialect exists purely for backward compatibility; every current feature (and everything below) assumes dialect 3. It is worth knowing about mainly because a dialect-1 legacy database behaves surprisingly until migrated.

## Firebird's type system

Firebird is **statically and strongly typed**: every column and PSQL variable has a declared type, checked at compile and run time, with well-defined implicit conversions. Internally each value carries a descriptor (`struct dsc` in `src/common/dsc.h`) with a `dtype` code, length, scale and character set — the same descriptor the [on-disk record header](on-disk-structure.md#inside-a-data-page-records-and-version-deltas) references. Two Firebird-specific type-system features stand out:

- **Domains** — named, reusable type definitions with an optional default, `NOT NULL`, and `CHECK` constraint (`CREATE DOMAIN email AS VARCHAR(255) CHECK (VALUE LIKE '%@%')`). Columns declared `AS <domain>` inherit all of it. PostgreSQL has the same feature; MySQL and SQLite do not.
- **Character sets and collations per column** — every text column has a character set (UTF8, WIN1252, NONE, …) and collation, independent of other columns; `NONE` means "bytes, uninterpreted" (the source of the [node-firebird charset gotcha](firebird-wire-protocol.md#worked-examples) and issue [#422](https://github.com/hgourvest/node-firebird/issues/422)).

## Firebird data types in depth

The type set, with the version each arrived (verified live on Firebird 6 unless noted):

```mermaid
flowchart TB
    subgraph NUM["Numeric"]
        N1["SMALLINT / INTEGER / BIGINT<br/>(16/32/64-bit)"]
        N2["INT128 (128-bit)<br/>— FB4"]
        N3["NUMERIC / DECIMAL(p,s)<br/>exact, up to 38 digits"]
        N4["FLOAT / DOUBLE PRECISION<br/>(IEEE-754 binary)"]
        N5["DECFLOAT(16|34)<br/>IEEE-754 decimal — FB4"]
    end
    subgraph STR["Character / binary"]
        S1["CHAR(n) / VARCHAR(n)<br/>per-column charset + collation"]
        S2["BLOB SUB_TYPE TEXT<br/>(large text)"]
        S3["BLOB SUB_TYPE BINARY<br/>(arbitrary bytes)"]
    end
    subgraph DT["Date / time"]
        D1["DATE / TIME / TIMESTAMP"]
        D2["TIME WITH TIME ZONE<br/>TIMESTAMP WITH TIME ZONE — FB4"]
    end
    subgraph OTH["Other"]
        O1["BOOLEAN — FB3"]
        O2["ARRAY (multi-dimensional)<br/>— unusual; over BLOB"]
        O3["domains, generators (sequences),<br/>identity columns"]
    end
```

_Figure 1: Firebird's data types, grouped, with the version each was introduced_

Verified live in one insert: `BOOLEAN` (`<true>`), `INT128` holding its maximum `170141183460469231731687303715884105727`, `DECIMAL(34,4)`, `DECFLOAT(34)` at `9.99…E+6144`, `TIMESTAMP WITH TIME ZONE` as `2026-07-18 12:00:00 Europe/Bucharest` (named IANA zone, not just an offset), and `TIME WITH TIME ZONE`. Two entries deserve emphasis:

- **DECFLOAT** (IEEE-754 decimal floating point, 16 or 34 significant digits) — exact decimal arithmetic with a vast range, ideal for money and scientific values where binary `DOUBLE` rounding is unacceptable. Firebird and (via its `DECFLOAT`/`NUMERIC`) a few others expose this; it is not universal.
- **INT128** — a true 128-bit integer, useful for high-precision fixed-point and large identifiers; PostgreSQL and MySQL top out at 64-bit `BIGINT` in core.
- **ARRAY** — Firebird has had a multi-dimensional array column type since InterBase (implemented over BLOBs). It is unusual among SQL databases (PostgreSQL is the other notable one) and rarely used, but it is there.

What Firebird lacks natively: a dedicated **JSON** type (JSON is stored as text and manipulated with functions) and a native **UUID** type (a `CHAR(16) CHARACTER SET OCTETS` with `GEN_UUID()` is the idiom).

## Procedural SQL and other language features

Firebird's procedural language, **PSQL**, runs stored procedures, functions, triggers, packages and `EXECUTE BLOCK` anonymous blocks inside the engine. The `doc/sql.extensions/` set documents a modern feature list: common table expressions (including recursive), `MERGE`, window functions, `FILTER` on aggregates, `LISTAGG`, `OFFSET/FETCH`, boolean expressions, packages, computed/identity columns, global and (FB6) created local temporary tables, and — new in Firebird 6 — **SQL schemas** (every object now lives in a schema such as `PUBLIC`, visible in the [monitoring](monitoring-and-tuning.md) and [on-disk](on-disk-structure.md#inspecting-the-structure-validated-with-gstat) output; the namespace, the search path and the resolution rules are the subject of [Schemas and Name Resolution](schemas-and-name-resolution.md)). This puts Firebird's SQL surface broadly on par with the other server databases; the [architecture comparison](architecture-comparison.md) covers the execution engine behind it.

## `RETURNING`: what a DML statement answers

`INSERT`, `UPDATE`, `DELETE`, `UPDATE OR INSERT` and `MERGE` can all end
in a `RETURNING` clause, and the clause is more interesting than "give me
the generated id". Four rules, each measurable on a live server:

- **It takes value EXPRESSIONS, not just columns.** `RETURNING ID`,
  `RETURNING N * 2`, `RETURNING UPPER(S) AS U`, `RETURNING CAST(B AS
  VARCHAR(30))`, `RETURNING 1` are all legal, and each is described
  exactly as the same expression in a select list would be — including
  the engine's operator names for an un-aliased one (`MULTIPLY`, `ADD`,
  `CONCATENATION`, `CAST`, `CASE`). An alias overwrites the *alias* only:
  `RETURNING N * 2 AS DOUBLED` describes with name `MULTIPLY` and alias
  `DOUBLED`, because `DsqlAliasNode::setParameterName` touches
  `par_alias` and leaves the source name the expression set.
- **Every returned column is nullable** — even one the table declares
  `NOT NULL`. `RETURNING ID` over an `ID INTEGER NOT NULL` describes
  `Nullable` where the *same column in a `SELECT` does not*. The clause
  answers the row a statement touched, and a statement that touched no
  row answers nothing at all.
- **Which row you get depends on the verb.** `INSERT` and `UPDATE`
  return the row as it stands *after* the statement (the after-image,
  defaults and `BEFORE` triggers included); `DELETE` returns the row as
  it *was*. Since Firebird 5, a multi-row `UPDATE`/`DELETE` returns one
  row per affected row — the clause is a cursor, not a singleton.
- **`OLD.` and `NEW.` are available exactly where there are two rows to
  tell apart.** An `UPDATE` has a before-image and an after-image and
  names them both: `RETURNING OLD.N, NEW.N, N` over `SET N = N + 1`
  answers `10, 11, 11` — a bare name is `NEW`, and so is the target's
  own name or alias. They compose like any other value, so
  `RETURNING NEW.N - OLD.N` is the delta and `RETURNING UPPER(OLD.S)`
  the old string upper-cased. The describe does *not* distinguish them:
  all three columns above come back named `N` against the target table.

  An `INSERT` and a `DELETE` have **one** row, and there the qualifiers
  do not exist at all — `INSERT ... RETURNING NEW.ID` is
  `Column unknown, "NEW"."ID"` even though the column plainly exists,
  and the statement does not run. (Inside a `MERGE`, where the target is
  named by its alias, `NEW.` resolves to that after-image.)

  This is worth stating carefully because the natural generalisation
  from the `INSERT` case — "`OLD.`/`NEW.` are PSQL trigger contexts, not
  DSQL" — is wrong, and wrong in the direction that makes a
  reimplementation refuse working SQL. [fire-crab](firebird-rust-conversion.md)
  carried exactly that sentence, in a code comment, citing exactly that
  probe.

- **The star is a whole production, not a column.** `RETURNING *`
  answers the affected row, and every *qualified* star works too:
  `T.*`, `NEW.*`, `OLD.*`, an alias's `x.*`, and `OLD.*, NEW.*`
  together — the before-image's columns first, then the after-image's,
  each described against the target table. A qualified star may share
  the list with ordinary columns (`RETURNING OLD.*, N`); a **bare** one
  may not, because the grammar takes `*` as an alternative to the whole
  list rather than as an item in it, so `RETURNING *, OLD.N` is a
  syntax error rather than a wider row.
- **A `MERGE` has three rows, and names all three.** The target's
  after-image and before-image as above, and the SOURCE row under the
  source's own alias: `MERGE INTO T t USING O o ON ... WHEN MATCHED
  THEN UPDATE SET t.N = o.K RETURNING o.ID, o.K, t.N` is legal, `o.*`
  expands the source, and a source column *describes against the source
  table* — the only place in the language where a `RETURNING` column
  does not name the DML target. On a row taken by `WHEN NOT MATCHED`,
  `OLD.` is null rather than an error. A bare `*` there is the one
  shape that fails: it names both contexts at once and the engine
  raises 42702 on whatever column they share.

There is a wire-level asymmetry worth knowing when writing a driver: an
`INSERT ... RETURNING` announces itself as statement type
`isc_info_sql_stmt_exec_procedure` (8), so a client executes it and reads
the singleton row straight off the response packet without ever opening a
cursor, while `UPDATE`/`DELETE ... RETURNING` announce a `SELECT`-shaped
type and are fetched. A driver that dispatches on the announced type —
which is what node-firebird and libfbclient both do — takes two different
paths through the same clause, and a server implementing the protocol has
to answer both.

## The describe is half the answer

A client does not read a result row; it reads a row *under a
description*. The describe says the type, the width, the scale and the
sub-type, and the value on the wire is only a raw integer or a run of
bytes until that description tells the client what to do with it. A
server can therefore hand back the correct bytes and still be wrong —
and the failure is invisible from either side alone, because the row
looks fine and the describe looks plausible. Four rules, each of which
this project got wrong first and measured afterwards.

**A computed length is still a length.** `SUBSTRING(V FROM 1 FOR 5)`
narrows the describe to five characters; `SUBSTRING(V FROM 1 FOR 5+0)`
cannot be narrowed statically, and the engine falls back to the source's
own width — a substring can only ever shrink its source, so the source's
width is always a safe announcement. `LPAD` and `RPAD` are the
interesting opposite: a pad can grow *past* its source, so a computed
pad length falls back to the widest `VARCHAR` the character set admits —
65533 bytes for `NONE` and `WIN1252`, 65532 for `UTF8`, which is 16383
characters times four bytes. That the byte figures differ per charset is
the tell that the cap is applied to the *character* count and the
multiplication happens afterwards.

The reason this matters more than a width usually does: a fallback that
loses the width tends to lose the *character set* with it, and a UTF-8
`straße` announced as `CHARACTER SET NONE` travels one byte per
character. The client renders `stra\xDF`. Nothing errors, no row is
missing, and the text is simply corrupt.

**A `UNION` describes one column and every branch answers under it.**
This is the rule with the sharpest teeth, because taking the first
branch's description and letting the other branches ride it produces a
number that is wrong rather than absent:

```sql
SELECT CAST(1.50 AS NUMERIC(9,2)) FROM RDB$DATABASE
UNION ALL
SELECT 100 FROM RDB$DATABASE
```

The second branch's raw `100` read under the first branch's scale of two
renders as **1.00**. The error is not cosmetic and does not stay put —
it flows into `SUM` over the union and into the row count of a `UNION
DISTINCT`, where two values that should differ collapse into one.

What the engine does instead is take **the widest branch, on each axis
independently**. The type climbs a ladder — `SMALLINT` beside `INTEGER`
answers `LONG` whichever comes first, `INTEGER` beside `BIGINT` answers
`INT64`, `NUMERIC(9,2)` beside `NUMERIC(30,4)` answers `INT128` — the
scale takes the widest of the branches', and one *approximate* branch
makes the whole column a `DOUBLE` regardless of what the exact branches
carried. Then every branch's value is converted to that column before it
goes on the wire.

**The sub-type is reconciled too, and by a different rule.** Scale takes
the widest; sub-type takes the *maximum of the family codes* — 0 plain
integer, 1 `NUMERIC`, 2 `DECIMAL`. `DECIMAL` beats `NUMERIC` whichever
branch it appears in, a third all-integer branch does not pull the
result back down, and — the case that reveals it is a genuinely separate
rule — an `INTEGER` beside a `NUMERIC(9,0)` agrees on both type and
scale and *still* announces sub-type 1.

**A fold keeps its source's family.** `SUM`, `AVG`, `MIN` and `MAX` over
a `NUMERIC` all answer sub-type 1 and over a `DECIMAL` sub-type 2,
grouped or not, and through a wrapping expression: `SUM(N * 2)` over a
`NUMERIC(9,2)` is `INT128`, scale −2, sub-type 1. `COUNT` is the one
fold with no source type to keep. And `MIN`/`MAX` keep the source's
*width* as well, because unlike `SUM` they select an existing value
rather than accumulating one — `MIN` over a `NUMERIC(9,2)` stays a
four-byte `LONG`, where `SUM` widens to `INT64`.

The trap in implementing that ladder is worth stating plainly, because
it is not in the arithmetic. The announced type and the *wire form the
encoder writes* are two different pieces of state, and they must move
together. An attempt here that set the describe's type and length while
leaving the encoder's form alone returned **6442450944.66** for 1.50 —
the four-byte value landing in the high half of an eight-byte slot,
which is 1.5 × 2³². The same trap has a quieter version: an approximate
union announces scale 0, so an exact branch that skips the conversion
hands the encoder a scaled integer it cannot read as a float, and the
column silently answers `0.0`. A width you announce but do not write is
worse than a refusal, because it looks like an answer.

The same law governs more than `UNION`. A `CASE`, a `COALESCE`, an
`IIF`, a `DECODE` and the anchor/recursive pair of a recursive CTE all
describe one column that several branches answer under, and each needs
both halves — reconcile the description from every branch, then bring
every branch's value to it. Having only the first half is the worst
possible split, because it fails silently in a very specific way:

```sql
SELECT SUM(CASE WHEN <false> THEN CAST(1.50 AS NUMERIC(9,2))
                ELSE 100 END) FROM T
```

The engine answers 200.00. A server that announces scale 2 and hands
back the integer branch's raw `100` answers **2.00** — every row
contributing 1.00 instead of 100.00. `SUM(CASE WHEN ... THEN <amount>
ELSE 0 END)` is a workhorse idiom, so this is money, silently short by a
factor of a hundred.

What makes it worth dwelling on is *where it hides*. The direct
projection of that same conditional is correct, because the encoder
renders the value's own scale — the two errors cancel exactly as long as
nobody looks. The defect appears only once something **consumes** the
datum: an aggregate, or a `CAST` to text. So the expression tests clean
and the report built on it is wrong. The cure is to align the value
where the node is *built* rather than where it is read, which is also
the only place a reconciled description is available at all.

A few smaller rules fall out of the same family, each measurable: a
conditional's sub-type is the max family code of its branches, while
`NULLIF` takes its *first* operand's alone, because its value simply is
that operand. `MIN` and `MAX` describe whatever their source describes —
`MAX(ID+0)` is `INT64` not because folds widen expressions but because
`ID+0` is already `INT64`, the arithmetic having widened it before the
fold ever saw it. And a `UNION` of text branches takes the widest
length, which must be maxed in *characters*: a column carries its width
in the bytes of its own charset, so the same six-character union is 6
bytes under `WIN1252` and 24 under `UTF8`.

There is a sharper version of the same mistake, worth stating on its
own because it breaks a promise the protocol makes rather than merely
getting a number wrong. A scalar subquery — `SELECT (SELECT price FROM
items WHERE id = 7) FROM ...` — can be answered by running the inner
query once at prepare time and splicing its value into the statement as
a literal. That is a legitimate optimisation. What is not legitimate is
then describing the column from that literal, because the description
becomes a property of *the row that happened to be read*: the same
statement announces `INTEGER` when the stored value is small and
`BIGINT` when it is large. A client caches what `PREPARE` told it. A
describe that varies with the data is wrong even when every value it
returns is right.

The engine's rule is the simple one: a scalar subquery describes exactly
as its inner column does, down to the character set — a `CHAR(10)` stays
fixed-width text padded to the field, a `VARCHAR` stays varying, and a
`WIN1252` column keeps its charset under a `NONE` attachment while
rescaling to the attachment under `UTF8`, precisely as the bare column
would. Lose that and the value goes with it: text announced as
`CHARACTER SET NONE` but carrying UTF-8 bytes gets re-expanded by the
client into mojibake.

That last symptom is also a small lesson in how to localise a bug.
Comparing the two servers only tells you they disagree. Comparing the
*wrapped* read against the *unwrapped* read of the same column, on the
same server, tells you the wrapper is at fault — and checking the raw
bytes under three different attachment charsets showed that two of the
three were already correct, which proved the value round-trip was clean
and the entire defect lived in the description.

One reconciliation is left unimplemented here rather than guessed at: a
number beside `TEXT`, which the engine resolves by *rendering* the
number into the text column. That needs the value side to render exactly
as the engine does, digit for digit, so it refuses. Refusing is a
limitation; answering 6442450944.66 is a lie, and only one of the two is
safe to build on.

## Data type mapping across the four systems

A practical cross-reference (core types; each system has more):

| Concept | **Firebird** | **PostgreSQL** | **MySQL** | **SQLite** |
|---|---|---|---|---|
| 16/32/64-bit int | `SMALLINT` / `INTEGER` / `BIGINT` | same | same | `INTEGER` (dynamic width) |
| 128-bit int | **`INT128`** | `numeric` (no native int128) | `DECIMAL` (no native) | — |
| Exact decimal | `NUMERIC`/`DECIMAL` (≤38) | `numeric` (arbitrary) | `DECIMAL` (≤65 digits) | `NUMERIC` affinity (dynamic) |
| Decimal float | **`DECFLOAT(16\|34)`** | — (use `numeric`) | — | — |
| Binary float | `FLOAT` / `DOUBLE PRECISION` | `real` / `double precision` | `FLOAT` / `DOUBLE` | `REAL` |
| Boolean | `BOOLEAN` (FB3) | `boolean` | `TINYINT(1)` / `BOOL` alias | `INTEGER` (0/1) |
| Variable text | `VARCHAR(n)` (per-col charset) | `varchar`/`text` | `VARCHAR`/`TEXT` | `TEXT` (affinity) |
| Large text/binary | `BLOB SUB_TYPE TEXT/BINARY` | `text` / `bytea` | `TEXT`/`BLOB` families | `TEXT` / `BLOB` |
| Date / time | `DATE`/`TIME`/`TIMESTAMP` | same | same | text/numeric + functions |
| With time zone | **`TIMESTAMP WITH TIME ZONE`** (named zones, FB4) | `timestamptz` | `TIMESTAMP` (UTC conv.) | — |
| JSON | text + functions | **`json` / `jsonb`** | **`JSON`** | text + [JSON functions](https://sqlite.org/json1.html) |
| Array | **`ARRAY`** (multi-dim) | **arrays** (rich) | — (use JSON) | — |
| UUID | `CHAR(16) OCTETS` + `GEN_UUID()` | **`uuid`** | `BINARY(16)` / `UUID()` | — |
| Domains | **`CREATE DOMAIN`** | **`CREATE DOMAIN`** | — | — |
| Auto-increment | `IDENTITY` / generators | `serial` / `identity` | `AUTO_INCREMENT` | `AUTOINCREMENT` rowid |
| Typing | static/strong | static/strong | static/strong | **dynamic (affinity)** |

## Typing philosophy: strict vs dynamic

```mermaid
flowchart LR
    subgraph STRICT["Static / strong typing"]
        direction TB
        FB["Firebird<br/>declared type enforced,<br/>domains, per-col charset"]
        PG["PostgreSQL<br/>rich static types,<br/>extensible (CREATE TYPE)"]
        MY["MySQL<br/>static, but sql_mode<br/>controls strictness"]
    end
    subgraph DYN["Dynamic typing"]
        SL["SQLite<br/>type AFFINITY: a column<br/>suggests, doesn't enforce;<br/>STRICT tables opt back in"]
    end
    STRICT -. "opposite defaults" .- DYN
```

_Figure 2: The typing spectrum — three statically typed servers vs SQLite's dynamic type affinity (with opt-in STRICT tables)_

The sharpest contrast is SQLite. In SQLite, a column has a **type affinity** (a preference), not a constraint: you can store a string in an `INTEGER` column and SQLite keeps it ([flexible typing](https://sqlite.org/flextypegood.html) is defended as a feature for its use case). Firebird, PostgreSQL and MySQL reject or coerce such a value according to strict rules. SQLite's [`STRICT` tables](https://sqlite.org/stricttables.html) let you opt into enforcement per table, and MySQL's [`sql_mode`](https://dev.mysql.com/doc/refman/8.4/en/sql-mode.html) conversely lets you *relax* strictness (historically MySQL silently truncated or zero-filled invalid values until strict mode became the default). Firebird and PostgreSQL are the two that are strict by default and by design, with no "lenient mode".

## Discussion

**Firebird's type set is quietly one of the richest for numbers and time.** Its `INT128` and `DECFLOAT` give it native high-precision integer and decimal-float types that PostgreSQL and MySQL lack in core (they reach for arbitrary-precision `numeric`/`DECIMAL` instead), and its `TIMESTAMP WITH TIME ZONE` stores **named IANA zones**, not just offsets. For financial and scientific modelling this is a genuine advantage. Where Firebird trails is the semi-structured and identity types that the web era popularised: no native `JSON`/`jsonb` (PostgreSQL's is the gold standard) and no native `uuid` — both are workable with functions and octet strings, but they are idioms rather than first-class types.

**The dialect number is a Firebird peculiarity worth understanding once.** No other system version-stamps its SQL grammar the way Firebird's dialect 1/2/3 does. It is almost always invisible (everything new is dialect 3), but it explains the otherwise-baffling behaviour of old databases where double quotes mean strings and `DATE` carries a time — a direct fossil of the InterBase lineage traced in the [main paper](README.md).

**Static-by-default is the server consensus; SQLite's dynamic typing is the deliberate outlier.** Three of the four enforce declared types because multi-user, long-lived databases benefit from the guarantee; SQLite relaxes it because a single-application embedded store benefits more from flexibility and small size (the same trade-off as its [single-writer concurrency](embedded-architecture-comparison.md#the-decisive-difference-concurrency) and its [lack of a server](embedded-architecture-comparison.md)). Both directions are now converging slightly — SQLite added `STRICT` tables, MySQL made strict `sql_mode` the default — but the defaults still tell you what each system optimises for.

## Hands-on: samples, tests and debugging

### C++ sample — [`samples/cpp/types.cpp`](samples/cpp/types.cpp)

One table round-trips the headline types [described above](#firebird-data-types-in-depth) — `BOOLEAN`, `INT128` at its maximum, `DECFLOAT(34)` holding an exact `0.1`, `TIMESTAMP WITH TIME ZONE` with a named IANA zone, and a `CHECK`-constrained [domain](#firebirds-type-system). The sample shows both faces of the type system: the **wire type codes** straight from `IMessageMetadata::getType` (the client-side reflection of `struct dsc`'s `dtype`), and the **engine's own text rendering** of every value (`fb_sample.h` coerces output columns to VARCHAR, so the server's CVT rules do the formatting). It also inserts an invalid value into the domain column to show the `CHECK` travelling with the type.

```sh
cmake -B build samples && cmake --build build
./build/types            # default: inet://localhost//tmp/fbhandson/types.fdb
```

Verified output:

```text
domain CHECK rejected 'not-an-address':
    validation error for column "PUBLIC"."SHOWCASE"."MAIL", value "not-an-address"

column  wire type (IMessageMetadata::getType)
------  --------------------------------------
FLAG    32764 = SQL_BOOLEAN
BIG     32752 = SQL_INT128
MONEY   32762 = SQL_DEC34 (DECFLOAT(34))
BORN    32754 = SQL_TIMESTAMP_TZ
MAIL    448 = SQL_VARYING (VARCHAR)

FLAG BIG                                     MONEY BORN                                      MAIL
---- --------------------------------------- ----- ----------------------------------------- ----------------
TRUE 170141183460469231731687303715884105727 0.1   2026-07-21 12:00:00.0000 Europe/Bucharest user@example.com
```

Note the round-trip fidelity: INT128's full 39 digits, `0.1` exactly, and the *named zone* `Europe/Bucharest` — not an offset.

### fb-cpp sample — [`samples/fb-cpp/types.cpp`](samples/fb-cpp/types.cpp)

The same showcase table through [fb-cpp](https://github.com/asfernandes/fb-cpp) (vendored at [`extern/fb-cpp`](extern/fb-cpp)), the modern C++20 wrapper over the OO API — with the coercion trick removed. Where the OO-API sample cast every column to VARCHAR and let the server's CVT rules render text, this one fetches each column *typed*: `getBool` yields a C++ `bool`, `getBoostInt128` a real 128-bit integer (Boost.Multiprecision, so the program can recompute `(1 << 127) - 1` and compare), `getBoostDecFloat34` a 34-digit decimal that equals `BoostDecFloat34{"0.1"}` exactly, and `getTimestampTz` a `{std::chrono UTC instant, zone name}` pair. The wire type codes come from fb-cpp's cached `Descriptor` per column (`originalType`) instead of raw `IMessageMetadata::getType` calls, and the domain violation arrives as a typed `DatabaseException` with `getErrorCode()`.

```sh
cmake -B build samples && cmake --build build   # needs libboost-dev + libboost-filesystem-dev
./build/fbcpp_types
```

Verified: the same wire codes (32764, 32752, 32762, 32754, 448) via `Descriptor.originalType`; the CHECK fires as gds 335544347 with the same `validation error for column "PUBLIC"."SHOWCASE"."MAIL"` text; and the typed round-trip adds what VARCHAR coercion could not show — `== (1 << 127) - 1 computed in Boost? yes`, `== exactly 0.1? yes`, and the zone split into `zone = "Europe/Bucharest", UTC instant = 2026-07-21 09:00`.

### JavaScript sample — [`samples/nodejs/types.js`](samples/nodejs/types.js)

The same table through node-firebird 2.27 (`cd samples/nodejs && node types.js`) is a study in driver coverage: a pure-JavaScript wire-protocol driver must decode every wire type itself, and the FB4 types are exactly where it shows. Verified:

```text
flag   -> true  [boolean]
born   -> "2026-07-21T09:00:00.000Z"  [Date]
mail   -> "user@example.com"  [string]
big    -> "170141183460469231731687303715884105727"  [string]
money  -> "0.1"  [string]

server-side CAST(... AS VARCHAR) — the cross-check:
big    -> "170141183460469231731687303715884105727"  [string]
money  -> "0.1"  [string]
```

`BOOLEAN` maps to a native JS boolean and `TIMESTAMP WITH TIME ZONE` to a JS `Date` — the *instant* is correct (12:00 Bucharest = 09:00Z) but the zone name is gone, because a JS `Date` has nowhere to keep it. `INT128` and `DECFLOAT(34)` both arrive as exact decimal **strings** — a JS `number` can hold neither — and the server-side `CAST(... AS VARCHAR)`, the server's CVT conversion that the C++ helper uses for every column, prints the same digits as a cross-check. This is where the driver moved most: under node-firebird 2.11 the same run returned a **wrong** `INT128` (`0.170…`, a mis-applied scale) and failed the `DECFLOAT` fetch with −804, leaving the CAST as the only reliable route. The domain `CHECK` fires over the wire identically in both languages.

### Rust sample — [`samples/rust/src/bin/types.rs`](samples/rust/src/bin/types.rs)

The same showcase through [rsfbclient](https://github.com/fernandobatels/rsfbclient), Rust's Firebird client (`cd samples/rust && cargo run --bin types`), where the story is what a driver *makes* of the wire codes: rsfbclient folds the whole type system onto twelve `SqlType` variants. The sample's first table demonstrates the coarseness by declaration — `SMALLINT`, `INTEGER` and `BIGINT` all land in `Integer(i64)`, `CHAR` and `VARCHAR` both in `Text` — and what it keeps: `NUMERIC(9,2)` arrives as `Decimal`, a `FixedDecimal` of coefficient and scale, so the scaled exactness of dialect-3 NUMERIC survives into Rust, while `DOUBLE PRECISION` is `Floating(f64)`. Of the FB4 types, `INT128` has a variant of its own (`Int128(i128)`); `DECFLOAT` and `TIMESTAMP WITH TIME ZONE` have none, so the driver asks for them as VARCHAR and they arrive as `Text` — exact, and unlike node-firebird's zone-stripped `Date` with the zone name intact, but strings rather than typed values. The domain violation arrives as a typed `FbError::Sql { code, msg, .. }`, and an explicit `CAST(... AS VARCHAR)`, the server's own CVT rendering, yields the same text.

Verified: the coarse mapping prints `Integer(1_i64)`/`Integer(2_i64)`/`Integer(3_i64)` for the three integer widths and `Decimal(4.50)` for `NUMERIC(9,2)`; `SELECT * FROM showcase` fetches its row of 5 columns, and column-by-column the three FB4 types print `Int128(170141183460469231731687303715884105727_i128)`, `Text("0.1")` and `Text("2026-07-21 12:00:00.0000 Europe/Bucharest")`. The CHECK fires as `FbError::Sql, sqlcode -625` with the identical `validation error for column "PUBLIC"."SHOWCASE"."MAIL"` text, and the CAST route returns all 39 INT128 digits, `0.1` exactly, and `Europe/Bucharest` by name.

### Free Pascal sample — [`samples/fpc/types_demo.pas`](samples/fpc/types_demo.pas)

The same showcase through [fbintf](https://github.com/MWASoftware/fbintf) (vendored at [`extern/fbintf`](extern/fbintf)), MWA Software's Firebird Pascal API — the layer under IBX, driving the same libfbclient behind COM-style reference-counted interfaces (`make -C samples/fpc bin/types_demo && samples/fpc/bin/types_demo`; the file is `types_demo.pas` because a program named `types.pas` would shadow the FPC RTL unit `Types` that fbintf's uses-closure needs, breaking every build — the same clash that named the C++ twin `transactions_demo.cpp`). This is where the wrapper-family ladder tops out: everything the JS and Rust twins fetched as strings or not at all, fbintf hands over as real values — `INT128` and `DECFLOAT(34)` arrive as `TBCD` via `AsBCD` (FmtBCD, Pascal's arbitrary-precision decimal), `BOOLEAN` as a Pascal `boolean`, and `TIMESTAMP WITH TIME ZONE` decodes through `GetAsDateTime` to wall time, DST offset *and* the zone name. `IColumnMetaData` even names the wire codes itself (`GetSQLType` plus `GetSQLTypeName`), and the domain violation is a typed `EIBInterBaseError` with the gds code in `IBErrorCode`. One honest asymmetry against the C++ twin: `AsString` formats client-side in `FBSQLData` rather than through the server's CVT rules, so the text rendering follows the client's date format and prints the zone as its offset.

Verified: the metadata table names all five codes — `32764 = SQL_BOOLEAN`, `32752 = SQL_INT128`, `32762 = SQL_DEC34`, `32754 = SQL_TIMESTAMP_TZ`, `448 = SQL_VARYING`; the typed round-trip returns all 39 digits of INT128 max through `TBCD`, `0.1` exactly, and `2026-07-21 12:00:00 Europe/Bucharest (dst offset 180 min, zone id 65088)`; the CHECK fires as gds 335544347 with the same `validation error for column "PUBLIC"."SHOWCASE"."MAIL"` text; and the client-side `AsString` renders the same timestamp as `21-7-26 12:00:00.0000 +03:00` — offset, not name, the formatting asymmetry stated above.

### Python sample — [`samples/python/types_demo.py`](samples/python/types_demo.py)

The same showcase through [firebird-driver](https://github.com/FirebirdSQL/python3-driver), the FirebirdSQL project's own Python driver over libfbclient's OO API (`python3 samples/python/types_demo.py` — not `types.py`, which would shadow the standard-library module, the same clash that renamed the Pascal twin). Python sits at the top of the ladder with fbintf, and with less ceremony: every headline type arrives as a native value — `BOOLEAN` as `bool`, `INT128` as a plain `int` (Python integers are unbounded, so `2**127 - 1` compares exactly with no Boost or `TBCD`), `DECFLOAT(34)` as `decimal.Decimal` (an exact `0.1`, and visibly *not* equal to the float `0.1`), and `TIMESTAMP WITH TIME ZONE` as an aware `datetime` that keeps the zone *name*. The domain violation is a `DatabaseError` carrying `sqlcode` and `gds_codes`. Two honest seams: the wire codes come from the driver's per-column `ItemMetadata` (an `SQLDataType` enum, so it names them itself), which the driver documents as internal and reaches only as `Statement._out_desc`; and the public DB-API `cursor.description` is *wrong* for the FB4 types — its type code says `None` for `INT128` and `float` for `DECFLOAT(34)` even though the fetched values are `int` and `Decimal`. Trust the values, not the description.

Verified output:

```text
domain CHECK rejected 'not-an-address':
    sqlcode -625, gds 335544347: validation error for column "PUBLIC"."SHOWCASE"."MAIL", value "not-an-address"

column  wire type (ItemMetadata.datatype)   python type
------  ------------------------------   -----------
FLAG    32764 = BOOLEAN                bool
BIG     32752 = INT128                 None
MONEY   32762 = DEC34                  float
BORN    32754 = TIMESTAMP_TZ           datetime
MAIL      448 = VARYING                str

typed round-trip:
  FLAG  True
  BIG   170141183460469231731687303715884105727  == 2**127 - 1 ? True
  MONEY Decimal('0.1')  == Decimal("0.1") exactly ? True  (and 0.1 float? False)
  BORN  2026-07-21T12:00:00+03:00  zone=Europe/Bucharest
  MAIL  'user@example.com'
```

### Go sample — [`samples/go/types/main.go`](samples/go/types/main.go)

The same showcase through [firebirdsql](https://github.com/nakagami/firebirdsql), a pure-Go implementation of the wire protocol behind `database/sql` (`cd samples/go && go run ./types`). The metadata is public and standard: `rows.ColumnTypes()` gives each column's `DatabaseTypeName()` (the driver's name for the wire type) and `ScanType()` (the Go type it decodes to), so this is the twin where the description and the values agree. They agree on a modest rung of the ladder, though. Go has no built-in 128-bit integer or decimal type, and the driver adds no dependency for one, so `INT128` and `DECFLOAT(34)` arrive as exact decimal **strings**. The driver decodes the wire bytes itself — `big.Int` for `INT128`, its own IEEE 754 decimal128 decoder for `DECFLOAT` — and leaves the numeric type to the caller. Nothing is rounded through `float64` on the way: `math/big` confirms `2^127 - 1` and an exact `1/10`. `BOOLEAN` is a `bool`, the zoned timestamp is a `time.Time` whose `Location()` keeps the region name (see the [temporal Go twin](temporal-and-time-zones.md#go-sample--samplesgotemporalmaingo) for where that stops), and the domain violation is a `*firebirdsql.FbError` with `SQLCode` and `GDSCodes`.

Verified output:

```text
domain CHECK rejected 'not-an-address':
    sqlcode -625, gds 335544347: validation error for column "PUBLIC"."SHOWCASE"."MAIL", value "not-an-address"

column  wire type (DatabaseTypeName)  go type (ScanType)
------  ---------------------------  ------------------
FLAG    BOOLEAN                      bool
BIG     INT128                       string
MONEY   DECFLOAT(34)                 string
BORN    TIMESTAMP WITH TIMEZONE      time.Time
MAIL    VARYING                      string

typed round-trip:
  FLAG  true
  BIG   170141183460469231731687303715884105727  == 2^127 - 1 (big.Int) ? true
  MONEY "0.1"  == 1/10 exactly (big.Rat) ? true  (and float64 0.1? false)
  BORN  2026-07-21T12:00:00+03:00  Location=Europe/Bucharest
  MAIL  "user@example.com"
```

### Java sample — [`samples/java/src/main/java/fbsamples/Types.java`](samples/java/src/main/java/fbsamples/Types.java)

The same showcase through [Jaybird](https://github.com/FirebirdSQL/jaybird), the FirebirdSQL project's JDBC driver, on its default pure-Java wire protocol (`cd samples/java && mvn -q compile exec:exec -Dsample=Types`). Java sits at the top of the ladder with fbintf and firebird-driver, and needs no extra dependency, because `BigDecimal` and `BigInteger` are in the JDK. `INT128` arrives as an exact `BigDecimal` (`getObject(col, BigInteger.class)` compares equal to `2^127 - 1`). `DECFLOAT(34)` arrives as a `BigDecimal` equal to `new BigDecimal("0.1")` and visibly not to `new BigDecimal(0.1d)`. `BOOLEAN` is a `Boolean`. The zoned timestamp is an `OffsetDateTime` by default, and `getObject(col, ZonedDateTime.class)` brings back `Europe/Bucharest` (see the [temporal Java twin](temporal-and-time-zones.md)). The sample shows three faces per column. The wire code comes from Jaybird's GDS-ng layer, `FbStatement.getRowDescriptor()` on a statement prepared but never executed. The public JDBC metadata gives the `java.sql.Types` code, the Firebird type name and the Java class. The third face is the value itself. Unlike Python's DB-API `description`, the JDBC metadata here agrees with the values, but it shows where JDBC's own type vocabulary ends. `INT128` reports `java.sql.Types.NUMERIC`, because JDBC has no 128-bit integer type. `DECFLOAT` reports **2015**, Jaybird's vendor code `JaybirdTypeCodes.DECFLOAT`, which `java.sql.JDBCType.valueOf` rejects with an `IllegalArgumentException` (the first draft of the sample crashed on exactly that). The domain violation is an `SQLException` with SQLSTATE `23000` and gds `335544347`.

Verified output:

```text
domain CHECK rejected 'not-an-address':
    SQLState 23000, gds 335544347: validation error for column "PUBLIC"."SHOWCASE"."MAIL", value "not-an-address" [SQLState:23000, ISC error code:335544347]

column wire type (FbStatement)  JDBC getColumnType / getColumnTypeName              getColumnClassName
------ -----------------------  --------------------------------------------------- ------------------
FLAG   32764 = SQL_BOOLEAN      BOOLEAN / BOOLEAN                                   java.lang.Boolean
BIG    32752 = SQL_INT128       NUMERIC / INT128                                    java.math.BigDecimal
MONEY  32762 = SQL_DEC34        JaybirdTypeCodes.DECFLOAT (2015) / DECFLOAT         java.math.BigDecimal
BORN   32754 = SQL_TIMESTAMP_TZ TIMESTAMP_WITH_TIMEZONE / TIMESTAMP WITH TIME ZONE  java.time.OffsetDateTime
MAIL   448 = SQL_VARYING        VARCHAR / VARCHAR                                   java.lang.String

typed round-trip:
  FLAG  true  (Boolean)
  BIG   170141183460469231731687303715884105727  == 2^127 - 1 (BigInteger) ? true
  MONEY 0.1  == new BigDecimal("0.1") ? true  (and new BigDecimal(0.1d)? false)
  BORN  2026-07-21T12:00+03:00  (OffsetDateTime); as ZonedDateTime: 2026-07-21T12:00+03:00[Europe/Bucharest]
  MAIL  "user@example.com"

done.
```

### C# sample — [`samples/csharp/Samples/Types.cs`](samples/csharp/Samples/Types.cs)

The same showcase table through [FirebirdClient](https://github.com/FirebirdSQL/NETProvider) (`FirebirdSql.Data.FirebirdClient`), the FirebirdSQL project's ADO.NET provider, on its default managed wire protocol (`cd samples/csharp && dotnet run -- Types`). There are three faces per column. The first is the provider's own type, `GetSchemaTable()`'s `ProviderType`, an `FbDbType` whose members mirror the wire's `SQL_*` codes (`Int128`, `Dec34`, `TimeStampTZ`) while the numeric code itself stays inside the provider. The second is the Firebird type name (`GetDataTypeName`), and the third is the CLR type (`GetFieldType`). C# sits high on the ladder, though not on the BCL alone. `INT128` is a `System.Numerics.BigInteger`, exactly 2^127 − 1, and `BOOLEAN` is a `bool`. .NET has no 34-digit decimal float and no zoned timestamp, so the provider brings its own structs. `DECFLOAT(34)` arrives as an `FbDecFloat` holding `Coefficient` (a `BigInteger`) and `Exponent`, here exactly 1 × 10⁻¹, where a `double` would hold 0.10000000000000001. `TIMESTAMP WITH TIME ZONE` arrives as an `FbZonedDateTime`, a UTC `DateTime` plus the zone name (see the [temporal twin](temporal-and-time-zones.md) for the offset-zone gap). The domain violation is an `FbException` with `SQLSTATE` 23000 and gds 335544347.

Verified output:

```text
domain CHECK rejected 'not-an-address':
    SQLSTATE 23000, gds 335544347: validation error for column "PUBLIC"."SHOWCASE"."MAIL", value "not-an-address"

column FbDbType (ProviderType)  GetDataTypeName           GetFieldType
------ -----------------------  ------------------------- ------------
FLAG   Boolean                  BOOLEAN                   System.Boolean
BIG    Int128                   INT128                    System.Numerics.BigInteger
MONEY  Dec34                    DECFLOAT                  FirebirdSql.Data.Types.FbDecFloat
BORN   TimeStampTZ              TIMESTAMP WITH TIME ZONE  FirebirdSql.Data.Types.FbZonedDateTime
MAIL   VarChar                  VARCHAR                   System.String

typed round-trip:
  FLAG  True  (Boolean)
  BIG   170141183460469231731687303715884105727  == 2^127 - 1 ? True
  MONEY 1E-1  (FbDecFloat: Coefficient=1, Exponent=-1)  == new FbDecFloat(1, -1) ? True
        as double 0.1 the same value would be 0.10000000000000001
  BORN  2026-07-21 09:00:00Z Europe/Bucharest  (FbZonedDateTime)
  MAIL  "user@example.com"

done.
```

### Things to try

- Add an `INT128` overflow: insert `1.7e38` cast to `INT128`, or `SELECT 170141183460469231731687303715884105727 + 1` — watch dialect-3 exact arithmetic refuse instead of wrapping.
- Change the C++ `attach` charset from `UTF8` to `NONE` and re-run: the `TIMESTAMP_TZ` text is unchanged (dates don't transliterate) but accented text in `mail` would arrive as raw bytes — the [per-column charset](#firebirds-type-system) mechanics, explored fully in [internationalization.md](internationalization.md).
- Create a dialect-1 database (`isql -sqldialect 1`) and watch `"double quotes"` become string literals and `DATE` grow a time part.
- In `types.js`, try `SELECT big + 0 FROM showcase` — the sum comes back as INT128 too, so the CAST workaround is needed for computed columns as well.

### Debugging this in C++ (gdb)

With a [debug build of the engine](debugging-firebird.md), the type machinery is directly observable:

```gdb
break CVT_move_common      # src/common/cvt.cpp:1678 — every type conversion funnels here
break datetime_to_text     # cvt.cpp:2363 — fires when the TIMESTAMP_TZ column becomes text
break Firebird::Int128::toString   # src/common/Int128.cpp:123 — INT128 rendered to digits
break EVL_validate         # src/jrd/evl.cpp:599 — the domain CHECK being evaluated
```

`CVT_move_common` receives the two descriptors (`const dsc* from, dsc* to`) this document's [type-system section](#firebirds-type-system) describes — print `from->dsc_dtype` and `to->dsc_dtype` to watch the sample's VARCHAR coercion happen one column at a time. When the invalid `mail` insert runs, `EVL_validate` evaluates the domain's `CHECK` and its error path posts `isc_not_valid_for` (`evl.cpp:662`) — the backtrace shows the assignment node that carried the domain's validation expression into the INSERT. The [debugging guide](debugging-firebird.md) explains how to run the sample against an embedded engine so these breakpoints fire in-process.

## Further research

**Firebird**

- [`doc/sql.extensions/README.data_types`](https://github.com/FirebirdSQL/firebird/blob/master/doc/sql.extensions/README.data_types), [`README.floating_point_types.md`](https://github.com/FirebirdSQL/firebird/blob/master/doc/sql.extensions/README.floating_point_types.md) (DECFLOAT/INT128), [`README.time_zone.md`](https://github.com/FirebirdSQL/firebird/blob/master/doc/sql.extensions/README.time_zone.md), [`README.schemas.md`](https://github.com/FirebirdSQL/firebird/blob/master/doc/sql.extensions/README.schemas.md).
- The full [Firebird language reference](https://firebirdsql.org/file/documentation/pdf/en/refdocs/fblangref50/firebird-50-language-reference.pdf) (PDF) and the [`doc/sql.extensions/`](https://github.com/FirebirdSQL/firebird/tree/master/doc/sql.extensions) directory for every SQL feature.

**PostgreSQL**

- [Data types](https://www.postgresql.org/docs/current/datatype.html), [JSON types](https://www.postgresql.org/docs/current/datatype-json.html), [Arrays](https://www.postgresql.org/docs/current/arrays.html), [Domains](https://www.postgresql.org/docs/current/domains.html).

**MySQL**

- [Data types](https://dev.mysql.com/doc/refman/8.4/en/data-types.html), [Server SQL modes](https://dev.mysql.com/doc/refman/8.4/en/sql-mode.html), [JSON](https://dev.mysql.com/doc/refman/8.4/en/json.html); MariaDB's [data types](https://mariadb.com/kb/en/data-types/).

**SQLite**

- [Datatypes and type affinity](https://sqlite.org/datatype3.html), [Flexible typing as a feature](https://sqlite.org/flextypegood.html), [STRICT tables](https://sqlite.org/stricttables.html), [JSON functions](https://sqlite.org/json1.html).

**Standards**

- [SQL:2016](https://en.wikipedia.org/wiki/SQL:2016), [IEEE 754](https://en.wikipedia.org/wiki/IEEE_754) (the basis of `DOUBLE` and `DECFLOAT`).
