# Numeric and Exact-Precision Arithmetic

`0.1 + 0.2` should equal `0.3`, and money should never quietly lose a cent — but binary floating point breaks both, so databases offer *exact* numeric types alongside the fast, lossy binary ones. This document describes Firebird 6's numeric type family — exact integers (including 128-bit), scaled-integer `NUMERIC`/`DECIMAL`, binary floats, and the distinctive **DECFLOAT** decimal floating-point types — with their internal representation, rounding and traps, grounded in the vendored source and demonstrated live, then compares exact arithmetic with PostgreSQL, MySQL and SQLite.

It extends the [SQL dialect and data types document](sql-dialect-and-types.md) (which introduced `INT128` and `DECFLOAT` in the type-system overview) with the arithmetic internals, and sits in the [reading guide](READING-GUIDE.md)'s Storage & data track.

**Table of Contents**

* [The numeric type family](#the-numeric-type-family)
* [Exact integers and scaled NUMERIC](#exact-integers-and-scaled-numeric)
* [Binary vs decimal floating point](#binary-vs-decimal-floating-point)
* [DECFLOAT: rounding and traps](#decfloat-rounding-and-traps)
* [Numeric arithmetic in action (validated)](#numeric-arithmetic-in-action-validated)
* [Comparison: PostgreSQL, MySQL, SQLite](#comparison-postgresql-mysql-sqlite)
* [Discussion](#discussion)
* [Further research](#further-research)

## The numeric type family

Firebird's numeric types split along two axes — **exact vs approximate**, and **integer vs fractional** (`dsc.h` classifies them with `DTYPE_IS_EXACT`, `DTYPE_IS_APPROX`, `DTYPE_IS_DECFLOAT`):

```mermaid
flowchart TB
    subgraph EXACT["Exact"]
        INT["integers (native)<br/>SMALLINT 16 · INTEGER 32<br/>BIGINT 64 · INT128 128"]
        NUM["NUMERIC / DECIMAL(p,s)<br/>= a scaled integer<br/>(short/long/int64/int128 + scale)"]
    end
    subgraph APPROX["Approximate — binary (IEEE 754)"]
        BIN["REAL / FLOAT — 32-bit single<br/>DOUBLE PRECISION — 64-bit double"]
    end
    subgraph DECFP["Decimal floating point (IEEE 754-2008)"]
        DF["DECFLOAT(16) — Decimal64 (16 digits)<br/>DECFLOAT(34) — Decimal128 (34 digits)"]
    end
    EXACT -.->|"exact results"| USE1["money, counts, ids"]
    APPROX -.->|"fast, lossy"| USE2["science, ratios"]
    DECFP -.->|"exact decimal + huge range"| USE3["finance, high-precision"]
```

_Figure 1: Firebird's numeric types — exact integers and scaled NUMERIC, approximate binary floats, and the DECFLOAT decimal floating-point types_

## Exact integers and scaled NUMERIC

The exact integer types are stored as native machine integers of 16, 32, 64 and — since Firebird 4 — **128 bits** (`INT128`). A native 128-bit integer is rare (PostgreSQL and MySQL cap at 64-bit `BIGINT` in core), useful for very large identifiers and high-precision fixed-point intermediates.

**`NUMERIC(p, s)` / `DECIMAL(p, s)` are stored as a *scaled integer*.** The value is kept as an ordinary integer and the descriptor's `dsc_scale` records the decimal-point position: `NUMERIC(18, 4)` holding `12345.6789` is stored as the integer `123456789` with scale `-4`, so the true value is `123456789 × 10⁻⁴`. The backing integer widens with the precision — `short`/`long`/`int64`/`int128` — so `NUMERIC` supports up to **38 significant digits** (backed by `INT128`). This scaled-integer scheme is what makes `NUMERIC` **exact**: every value is an integer under the hood, so addition and subtraction are exact and multiplication scales predictably — no binary rounding.

## Binary vs decimal floating point

Firebird has *two* families of floating point ([`README.floating_point_types.md`](https://github.com/FirebirdSQL/firebird/blob/master/doc/sql.extensions/README.floating_point_types.md)):

- **Approximate / binary** — `REAL`/`FLOAT` (32-bit IEEE single) and `DOUBLE PRECISION` (64-bit IEEE double), plus `FLOAT(p)` selecting single or double by significand bits. Fast, hardware-accelerated, but **base-2**: values like `0.1` have no exact binary representation, so `0.1 + 0.2 ≠ 0.3` exactly — fine for science, wrong for money.
- **Decimal floating point (DECFLOAT)** — `DECFLOAT(16)` is **IEEE 754-2008 Decimal64** (16 significant digits) and `DECFLOAT(34)` is **Decimal128** (34 significant digits, exponent range to ±6144). These represent numbers in **base 10**, so `0.1`, `0.2`, `0.3` are exact, *and* they float — combining the exactness of decimal with an enormous dynamic range that a fixed-scale `NUMERIC` can't match.

DECFLOAT is the distinctive one: it is **exact decimal arithmetic that also floats**. `NUMERIC` is exact but fixed-scale (bounded precision, fixed decimal places); binary `DOUBLE` floats but is inexact in decimal; DECFLOAT is exact-in-decimal *and* floating — ideal for financial and scientific values where both correctness and range matter. Firebird implements it via the IBM decNumber/decimal library.

## DECFLOAT: rounding and traps

Because DECFLOAT is a full IEEE decimal implementation, Firebird exposes its **rounding mode** and **exception traps** as session settings (`SET DECFLOAT`, parsed in `parse.y`):

- **`SET DECFLOAT ROUND <mode>`** — the rounding applied when a result exceeds the available digits: `CEILING`, `FLOOR`, `UP`, `DOWN`, `HALF_UP`, `HALF_DOWN`, `HALF_EVEN` (banker's rounding, the default), and `REROUND`. This is far more explicit control than most databases offer.
- **`SET DECFLOAT TRAPS TO <list>`** — which IEEE conditions raise an error instead of returning a special value: `Division_by_zero`, `Inexact`, `Invalid_operation`, `Overflow`, `Underflow`. The default trap set is `Division_by_zero, Invalid_operation, Overflow` (`doc/sql.extensions/README.data_types`), so a division by zero *raises* out of the box; clearing the traps (`SET DECFLOAT TRAPS TO` with an empty list) lets the same operation yield `Infinity`/`NaN` instead.

These are per-session (settable in an `ON CONNECT` trigger for a database-wide default), giving applications precise, auditable control over financial rounding behavior.

## Numeric arithmetic in action (validated)

Real output from a live Firebird 6 server:

```sql
-- DECFLOAT is exact decimal; binary DOUBLE is not:
SELECT CAST(0.1 AS DECFLOAT(34)) + CAST(0.2 AS DECFLOAT(34));   -- 0.3   (exact)
SELECT CAST(1 AS DECFLOAT(34)) / 3;    -- 0.3333333333333333333333333333333333  (34 digits)

-- NUMERIC as a scaled integer:
SELECT CAST(12345.6789 AS NUMERIC(18,4)),      -- 12345.6789  (int 123456789, scale -4)
       CAST(123456789 AS NUMERIC(18,4));        -- 123456789.0000

-- INT128 full 128-bit range, NUMERIC up to 38 digits:
SELECT CAST(170141183460469231731687303715884105727 AS INT128),   -- 2^127 - 1
       CAST(99999999999999999999999999999999999999 AS NUMERIC(38,0));  -- 38 nines

-- rounding mode changes the result:
SET DECFLOAT ROUND CEILING;
SELECT CAST(1 AS DECFLOAT(16)) / 3 * 3;   -- 1.000000000000001  (rounded up)

-- traps turn IEEE special values into errors:
SET DECFLOAT TRAPS TO Division_by_zero;
SELECT CAST(1 AS DECFLOAT(16)) / CAST(0 AS DECFLOAT(16));
--   SQLSTATE 22012: Decimal float divide by zero
```

Every behavior held: `DECFLOAT` summed `0.1 + 0.2` to exactly `0.3`, produced 34 digits of `1/3`, `NUMERIC` round-tripped its scaled value, `INT128` reached `2¹²⁷−1`, the `CEILING` rounding mode pushed an inexact result up, and the `Division_by_zero` trap raised SQLSTATE 22012 instead of returning infinity. This is a complete IEEE decimal arithmetic system with application-controlled rounding.

## Comparison: PostgreSQL, MySQL, SQLite

| Aspect | **Firebird** | **PostgreSQL** | **MySQL** | **SQLite** |
|---|---|---|---|---|
| 128-bit integer | **`INT128`** (native) | No (use `numeric`) | No (use `DECIMAL`) | No |
| Exact fixed decimal | `NUMERIC/DECIMAL` (≤38, scaled int) | [`numeric`](https://www.postgresql.org/docs/current/datatype-numeric.html) (arbitrary, ≤~131072 digits) | [`DECIMAL`](https://dev.mysql.com/doc/refman/8.4/en/fixed-point-types.html) (≤65 digits) | **None native** ([decimal ext](https://sqlite.org/src/doc/trunk/ext/misc/decimal.c)) |
| **Decimal floating point** | **`DECFLOAT(16/34)`** (IEEE decimal64/128) | No | No | No |
| Binary float | `REAL`/`DOUBLE` | `real`/`double precision` | `FLOAT`/`DOUBLE` | `REAL` |
| Default numeric storage | typed columns | typed columns | typed columns | **`INTEGER`/`REAL` only** (affinity) |
| Rounding control | **`SET DECFLOAT ROUND`** (8 modes) | round-half-to-even (fixed) | round-half-up (fixed) | fixed |
| Exception traps | **`SET DECFLOAT TRAPS`** | errors on overflow | errors/warnings by mode | none |
| Exact money out of the box | **Yes** (`NUMERIC`/`DECFLOAT`) | Yes (`numeric`/`money`) | Yes (`DECIMAL`) | **No** (`REAL` rounding) |
| Backing implementation | decNumber (decimal); native ints | arbitrary-precision `numeric` | packed `DECIMAL` | C `double` |

## Discussion

**DECFLOAT is Firebird's standout numeric feature — none of the other three have it.** PostgreSQL, MySQL and SQLite all offer *exact fixed-scale* decimal (`numeric`/`DECIMAL`) but none offers **decimal *floating* point**. The difference matters when you need both exactness *and* a wide dynamic range: a `NUMERIC(18,2)` money column is exact but capped in magnitude and fixed at two places, whereas `DECFLOAT(34)` is exact in decimal *and* floats across 34 significant digits with a vast exponent — the natural type for aggregating values that span from fractions of a cent to trillions, or for scientific computation that must not accumulate binary rounding error. Firebird (following the IEEE 754-2008 decimal standard and IBM's decimal work) brought this into SQL where the others rely on their fixed-scale decimal or lose exactness in `double`.

**On the common cases the four converge, with SQLite the exception.** For ordinary exact decimal — money, invoices, ledgers — Firebird's scaled-integer `NUMERIC`, PostgreSQL's arbitrary-precision `numeric`, and MySQL's packed `DECIMAL` are all correct and interchangeable in spirit (PostgreSQL wins on maximum precision, Firebird on the native `INT128` backing and the `DECFLOAT` option). **SQLite is the odd one out: it has no native exact decimal type at all** — its numeric storage classes are 64-bit `INTEGER` and IEEE `REAL` (`double`), so storing money as a number invites the classic binary-rounding bug, and exact decimal requires the loadable decimal extension or storing scaled integers/text by hand. This is the [embedded-vs-server trade-off](embedded-architecture-comparison.md) surfacing in arithmetic: the tiny library ships the two numeric types the CPU has, and pushes exact decimal to an extension.

**Firebird's explicit rounding and trap control is a quiet differentiator.** `SET DECFLOAT ROUND` (eight IEEE modes) and `SET DECFLOAT TRAPS` (raise on division-by-zero, inexact, overflow, …) give financial applications auditable, per-session control over exactly how rounding and exceptional results behave — where PostgreSQL and MySQL bake in a fixed rounding rule and SQLite offers nothing. Combined with `INT128` and `DECFLOAT`, it makes Firebird one of the stronger engines for high-precision and financial arithmetic — a domain where "close enough" is a bug.

## Hands-on: samples, tests and debugging

### C++ sample — [`samples/cpp/numerics.cpp`](samples/cpp/numerics.cpp)

Four experiments, one per section of this document: the residue of `(0.1 + 0.2) − 0.3` in binary vs decimal floating point; a **raw fetch** of `NUMERIC(18,4)` that prints the untouched output metadata (`IMessageMetadata::getType`/`getScale`) and the actual message bytes, proving the [scaled-integer claim](#exact-integers-and-scaled-numeric) on the wire; `INT128` at `2¹²⁷−1` and the overflow one step beyond; and the [`Division_by_zero` trap](#decfloat-rounding-and-traps) — on by default, then cleared with `SET DECFLOAT TRAPS TO` so the same query returns `Infinity`.

```sh
cmake -B build samples && cmake --build build
./build/numerics         # default: inet://localhost//tmp/fbhandson/numerics.fdb
```

Verified output:

```text
(0.1+0.2)-0.3 in DOUBLE PRECISION : 5.551115123125783e-17
(0.1+0.2)-0.3 in DECFLOAT(34)     : 0.0

NUMERIC(18,4) wire format: type=580 (SQL_INT64), length=8, scale=-4
message bytes (little-endian)  : 15 cd 5b 07 00 00 00 00
raw integer                    : 123456789
value = raw * 10^scale         : 123456789 * 10^-4 = 12345.6789

INT128 max  : 170141183460469231731687303715884105727
INT128 max+1: arithmetic exception, numeric overflow, or string truncation
-Integer overflow.  The result of an in

1/0 with default traps : Decimal float divide by zero.  The code attempted to divide
1/0 with traps cleared : Infinity
```

`0x075bcd15` = 123456789: the message really carries an ordinary little-endian `int64` plus `scale=-4` in the metadata — `NUMERIC` *is* an integer with a decimal-point annotation.

### fb-cpp sample — [`samples/fb-cpp/numerics.cpp`](samples/fb-cpp/numerics.cpp)

The same four experiments through [fb-cpp](https://github.com/asfernandes/fb-cpp) (vendored at [`extern/fb-cpp`](extern/fb-cpp)), the modern C++20 wrapper over the OO API, with each result arriving as its native C++ type: the binary residue as a `double`, the `DECFLOAT(34)` result as a real 34-digit `BoostDecFloat34` compared against zero in C++ rather than by string, and `INT128` as a Boost.Multiprecision integer. The scaled-integer claim needs no raw buffer walk here — `getScaledInt64()` returns the `{value, scale}` pair straight from the wire, matching the `Descriptor`'s `SQL_INT64` / scale −4 — and both failure modes surface as typed `DatabaseException`s with `getErrorCode()` instead of a status vector to format.

```sh
cmake -B build samples && cmake --build build   # needs libboost-dev + libboost-filesystem-dev
./build/fbcpp_numerics
```

Verified: the `DECFLOAT(34)` residue compares equal to zero in C++ (`== 0 in C++? yes`) while the `double` residue prints `5.5511151231257827e-17`; `getScaledInt64()` returns `value=123456789 scale=-4`; `INT128` max+1 throws `gds 335544321` (`arithmetic exception, numeric overflow, or string truncation`), the default-traps division throws `gds 335545139` (`Decimal float divide by zero`), and with traps cleared the same query returns `Infinity`.

### JavaScript sample — [`samples/nodejs/numerics.js`](samples/nodejs/numerics.js)

The twin (`cd samples/nodejs && node numerics.js`) adds a trap the C++ sample cannot show: **JavaScript itself only has IEEE binary doubles**, so node-firebird's decoding of scaled `NUMERIC` into a JS `Number` re-introduces the rounding problem the type exists to avoid. Verified:

```text
NUMERIC(18,4) 12345.6789    : 12345.6789   (JS number, exact — scaled int fits in 2^53)
NUMERIC(18,2) as JS number  : 90071992547409.92  <- off by a cent (raw int 9007199254740993 > 2^53)
NUMERIC(18,2) server text   : 90071992547409.93  <- the value the server actually stores
1/0 with default traps      : Decimal float divide by zero. ...
1/0 after SET DECFLOAT TRAPS TO : Infinity
```

The stored scaled integer `9007199254740993` exceeds `2⁵³`, so the driver's `Number` is off by a cent while the server-side `CAST(... AS VARCHAR)` shows the exact value. `DECFLOAT` shows the exact zero twice: `0.0` through the CAST route and, fetched raw, the string `"0"` — node-firebird 2.27 decodes `DECFLOAT` to a decimal string (as in [the types sample](sql-dialect-and-types.md#javascript-sample--samplesnodejstypesjs)), where 2.11 failed the raw fetch with −804. `SET DECFLOAT TRAPS TO` is session-level, so it persists across the driver's per-query transactions on the same attachment.

### Rust sample — [`samples/rust/src/bin/numerics.rs`](samples/rust/src/bin/numerics.rs)

The same scenario through [rsfbclient](https://github.com/fernandobatels/rsfbclient), Rust's Firebird client (`cd samples/rust && cargo run --bin numerics`). Rust has exact integers, and rsfbclient keeps the wire's: a scaled `NUMERIC` arrives as `SqlType::Decimal(FixedDecimal)` — coefficient plus scale, the scaled `SQL_INT64` itself — so the 2^53 trap of the JS twin appears only when the program asks for it, by fetching the column as `f64`. The sample fishes the `raw_type` off the returned `Column` to show the wire said 580 (`SQL_INT64`), then fetches the same value both ways. `INT128` arrives as a native `i128`. `DECFLOAT` has no Rust-side type: the driver rewrites the XSQLVAR to `SQL_VARYING`, so the value arrives as exact decimal text — fetchable as `String`, refused as `f64` — and the sample uses the server-side `CAST(... AS VARCHAR)` to demonstrate exactness and the trap toggle.

Verified: `(0.1+0.2)-0.3` gives `5.551115123125783e-17` in DOUBLE PRECISION and exactly `0.0` in DECFLOAT(34) via CAST; a raw DECFLOAT `1.5` fetches as the String `1.5` and is refused as f64 with `Can't convert Text("1.5") column to f64`. `NUMERIC(18,4)` `12345.6789` is delivered as `FixedDecimal { coefficient: 123456789, scale: -4 }` on wire type 580, and `NUMERIC(18,2)` `90071992547409.93` comes back exact as a `FixedDecimal` (coefficient 9007199254740993) but as f64 `90071992547409.94` — off by a cent, raw scaled int 9007199254740993 > 2^53 — against the server text `90071992547409.93`. INT128 max is fetched as an `i128` equal to `i128::MAX`, max+1 raises `sql error -802: arithmetic exception, numeric overflow, or string truncation`, and DECFLOAT 1/0 flips from `sql error -901: Decimal float divide by zero` to `Infinity` after `SET DECFLOAT TRAPS TO` on the same transaction.

### Free Pascal sample — [`samples/fpc/numerics.pas`](samples/fpc/numerics.pas)

The same four experiments through [fbintf](https://github.com/MWASoftware/fbintf) (vendored at [`extern/fbintf`](extern/fbintf)), MWA Software's Firebird Pascal API — the layer under IBX — driving the same libfbclient behind COM-style reference-counted interfaces (`make -C samples/fpc bin/numerics && samples/fpc/bin/numerics`). Where the OO-API twin digs the scaled integer out of the raw message buffer, fbintf hands it over as a first-class object: `ISQLData.GetAsNumeric` returns an `IFBNumeric` whose `getRawValue` is the untouched wire integer and `getScale` the wire scale — and the instructive contrast sits one line below it: `AsInt64` on the same column does *not* give you the raw integer, it **rescales** to a whole number, silently discarding the fraction. `INT128` arrives typed as `TBCD` via `GetAsBCD` — the value the Rust twin holds as an `i128`. One fbintf gap the sample works around: `TBCD` has no representation for DECFLOAT's special values, so an untrapped `Infinity` would decode as 0 — the sample lets the engine render it to VARCHAR instead.

Verified: the residue is `5.55111512312578E-17` in DOUBLE PRECISION and `0` in DECFLOAT(34); the NUMERIC(18,4) column describes as type 580 `SQL_INT64` scale −4, `getRawValue` returns `123456789` with `getScale` −4 (`123456789 * 10^-4 = 12345.6789` via `getAsString`) while `AsInt64` returns the rescaled `12345`; INT128 max prints in full via `AsBCD` and max+1 raises `gds 335544321` (numeric overflow); DECFLOAT 1/0 raises `gds 335545139` (`Decimal float divide by zero`) by default and returns the engine-rendered `Infinity` after `SET DECFLOAT TRAPS TO`.

### Python sample — [`samples/python/numerics.py`](samples/python/numerics.py)

The same four experiments through [firebird-driver](https://github.com/FirebirdSQL/python3-driver), the FirebirdSQL project's own Python driver over the same libfbclient OO API (`python3 samples/python/numerics.py`). Python is the one twin language whose standard library already has the engine's exact types, and the driver uses them: `NUMERIC` decodes to `decimal.Decimal`, `INT128` to an arbitrary-precision `int` (compared against `2**127-1` in Python), `DECFLOAT` to `Decimal` with `Infinity` as a real special value — so the 2⁵³ trap the JS twin falls into (and the Rust twin only by asking for `f64`), and the `TBCD` gap the Pascal twin works around, simply do not arise. The other side of that convenience is the raw fetch: `cursor.description` reports only the Python type and the scale (and precision 0 for an expression column), so the wire type and message bytes are reached through the statement's *private* `_out_desc`/`_out_buffer` — the `ItemMetadata` the driver unpacks from. The sample adds a 4b the other twins lack: the trap setting carried in the DPB (`isc_dpb_decfloat_traps`, via a registered database config's `decfloat_traps`) instead of `SET DECFLOAT TRAPS TO`.

Verified output:

```text
(0.1+0.2)-0.3 in DOUBLE PRECISION : 5.551115123125783e-17  (float)
(0.1+0.2)-0.3 in DECFLOAT(34)     : Decimal('0.0')  (== 0: True)

NUMERIC(18,4) wire format: type=580 (SQL_INT64), length=8, scale=-4
message bytes (little-endian)  : 15 cd 5b 07 00 00 00 00
raw integer                    : 123456789
value = raw * 10^scale         : 123456789 * 10^-4 = Decimal('12345.6789')
cursor.description             : (<class 'decimal.Decimal'>, 20, 8, 0, -4, False)

INT128 max  : 170141183460469231731687303715884105727 (== 2**127-1: True)
INT128 max+1: arithmetic exception, numeric overflow, or string truncation (sqlcode -802)

1/0 with default traps     : Decimal float divide by zero.  The code attempted to divide a DECFLOAT value by zero.
1/0 with traps cleared     : Decimal('Infinity')
1/0 with DPB traps='Inexact' : Decimal('Infinity')

done.
```

### Go sample — [`samples/go/numerics/main.go`](samples/go/numerics/main.go)

The same four experiments through [firebirdsql](https://github.com/nakagami/firebirdsql), the pure-Go wire-protocol driver behind `database/sql` (`cd samples/go && go run ./numerics`). Its answer to the representation question is the opposite of the JS twin's: every exact type arrives as a decimal **string** the driver formats itself from the wire integer and the scale — scaled `NUMERIC` and `INT128` through `math/big`, `DECFLOAT` through the driver's own decimal64/128 decoder, `Infinity` and `NaN` included. No `float64` ever sits in between, so the 2⁵³ cent survives, and `INT128` and `DECFLOAT` need no server-side `CAST`. The price is the one the Python twin pays differently: the message buffer is private, so the scaled-integer claim is read off `database/sql`'s `ColumnType` metadata (`DatabaseTypeName()` = `INT64`, `DecimalSize()` scale −4) rather than as raw bytes.

Verified output:

```text
(0.1+0.2)-0.3 in DOUBLE PRECISION : 5.551115123125783e-17  (Go float64)
(0.1+0.2)-0.3 in DECFLOAT(34)     : 0.0  (Go string)

NUMERIC(18,4) wire format: type=INT64, scale=-4, scan type string
value                          : 12345.6789
raw integer (digits, no point) : 123456789  -> 123456789 * 10^-4
NUMERIC(18,2) past 2^53        : 90071992547409.93  <- exact: raw 9007199254740993 never became a float64

INT128 max  : 170141183460469231731687303715884105727  (Go string)
INT128 max+1: arithmetic exception, numeric overflow, or string truncation (sqlcode -802, gds [335544321 335544779])

1/0 with default traps : Decimal float divide by zero.  The code attempted to divide a DECFLOAT value by zero. (sqlcode -901, gds [335545139])
1/0 with traps cleared : Infinity  (Go string)

done.
```

Strings are exact but not arithmetic: a Go program that wants to compute with these values parses them into `math/big` (`big.Int`, `big.Rat`) itself — the driver deliberately stops at a lossless representation.

### Java sample — [`samples/java/src/main/java/fbsamples/Numerics.java`](samples/java/src/main/java/fbsamples/Numerics.java)

The same four experiments through [Jaybird](https://github.com/FirebirdSQL/jaybird), the FirebirdSQL project's JDBC driver, on its pure-Java wire protocol (`cd samples/java && mvn -q compile exec:exec -Dsample=Numerics`). Like Python, Java ships the engine's exact types in its standard library, and Jaybird maps `NUMERIC`, `INT128` and `DECFLOAT` all to `java.math.BigDecimal`. The 2⁵³ cent therefore survives unless the program asks for `getDouble()`. `BigDecimal` has no `Infinity`, though. An untrapped `DECFLOAT` 1/0 cannot be fetched with `getBigDecimal()`; it comes back through `getDouble()` or as Jaybird's own IEEE type `org.firebirdsql.extern.decimal.Decimal64` via `getObject(1, Decimal64.class)`. That is the Pascal twin's `TBCD` gap, with a typed way out. The raw fetch goes below JDBC to the GDS-ng `FbStatement`. Its `FieldDescriptor` gives type 580 / scale −4, and its `RowValue` holds the field exactly as it crossed the wire. Those bytes are **XDR big-endian**: the same `0x075bcd15` the C++ twin read little-endian out of libfbclient's message buffer, before any client-side reordering. Trap setting 4b goes through the DPB, as in the Python twin, here as the `decfloatTraps` connection property (`isc_dpb_decfloat_traps`).

Verified output:

```text
(0.1+0.2)-0.3 in DOUBLE PRECISION : 5.551115123125783E-17  (Double)
(0.1+0.2)-0.3 in DECFLOAT(34)     : 0.0  (BigDecimal, signum 0)

NUMERIC(18,4) wire format: type=580 (SQL_INT64), length=8, scale=-4
field bytes (XDR, big-endian)  : 00 00 00 00 07 5b cd 15
raw integer                    : 123456789
value = raw * 10^scale         : 123456789 * 10^-4 = 12345.6789
NUMERIC(18,2) past 2^53        : 90071992547409.93 as BigDecimal, 90071992547409.94 as double

INT128 max  : 170141183460469231731687303715884105727  (BigDecimal, == 2^127-1: true)
INT128 max+1: arithmetic exception, numeric overflow, or string truncation; Integer overflow.  The result of an integer operation caused the most significant bit of the result to carry. (gds 335544779)

1/0 with default traps : Decimal float divide by zero.  The code attempted to divide a DECFLOAT value by zero. (gds 335545139)
1/0 with traps cleared : getDouble() = Infinity, getObject(Decimal64.class) = +Infinity
                         getBigDecimal() fails: Unsupported get conversion requested for field DIVIDE at index 1 (JDBC type DECFLOAT), target type: java.math.BigDecimal, reason: value +Infinity out of range
1/0 with decfloatTraps=Inexact (DPB) : Infinity
done.
```

`getErrorCode()` on the INT128 overflow is 335544779 (`isc_exception_integer_overflow`), not the 335544321 the other twins print. Jaybird reports the most specific code in the vector and keeps the generic one in the message. Its `double` rendering of the NUMERIC(18,2) value is .94, not node-firebird's .92: `BigDecimal.doubleValue()` rounds the exact decimal to the nearest double (…409.9375), where the JS driver divided an already-rounded integer.

### C# sample — [`samples/csharp/Samples/Numerics.cs`](samples/csharp/Samples/Numerics.cs)

The same four experiments through [FirebirdClient](https://github.com/FirebirdSQL/NETProvider), the FirebirdSQL project's ADO.NET provider, on its managed (pure C#) wire protocol (`cd samples/csharp && dotnet run -- Numerics`). .NET's `System.Decimal` is itself a scaled integer: a 96-bit coefficient plus a power-of-ten scale. So `NUMERIC` never passes through binary floating point on its way in, and `decimal.GetBits` shows the same `0x075bcd15` / scale 4 the C++ twin read out of the message buffer, now as the client type's own representation. The schema table reports `ProviderType=Numeric`, `ColumnSize=8` and `NumericScale=4`. `INT128` arrives as `BigInteger`. `DECFLOAT` arrives as the provider's own `FbDecFloat`, a `BigInteger` coefficient plus an exponent, so the residue prints as `0E-1`. Unlike Jaybird's `BigDecimal`, it has an `Infinity`, so the untrapped 1/0 is fetched as an ordinary value. There are two instructive costs. First, the 96-bit coefficient is narrower than `NUMERIC(38)`'s `INT128`: 10³⁰ fails on the client with `OverflowException`. That failure comes mid-fetch and leaves the attachment's implicit transaction unusable, so the next statement on it fails with `invalid transaction handle`, which is why the sample runs that probe on its own attachment. Second, the provider has no DPB property for the trap set, so traps are cleared in SQL only.

Verified output:

```text
(0.1+0.2)-0.3 in DOUBLE PRECISION : 5.551115123125783E-17  (Double)
(0.1+0.2)-0.3 in DECFLOAT(34)     : 0E-1  (FbDecFloat: coefficient 0, exponent -1)

NUMERIC(18,4) metadata   : ProviderType=Numeric, ColumnSize=8, NumericScale=4, DataType=System.Decimal
System.Decimal bits      : lo=0x075bcd15 mid=0 hi=0 scale=4
raw integer              : 123456789
value = raw * 10^-scale  : 123456789 * 10^-4 = 12345.6789
NUMERIC(18,2) past 2^53  : 90071992547409.93 as decimal, 90071992547409.92 as (double)decimal, 90071992547409.94 parsed

INT128 max  : 170141183460469231731687303715884105727  (BigInteger, == 2^127-1: True)
INT128 max+1: arithmetic exception, numeric overflow, or string truncation; Integer overflow.  The result of an integer operation caused the most significant bit of the result to carry. (gds 335544321)

1/0 with default traps : Decimal float divide by zero.  The code attempted to divide a DECFLOAT value by zero. (gds 335545139)
1/0 with traps cleared : inf  (FbDecFloat, == PositiveInfinity: True)
NUMERIC(38,0) = 10^30 : client-side OverflowException: Value was either too large or too small for a Decimal.
  same, cast to INT128 : invalid transaction handle (expecting explicit transaction start) (gds 335544332)
done.
```

The 2⁵³ cent survives as `decimal`. The two `double` renderings differ, though. Parsing the decimal's text gives the correctly rounded nearest double (…409.94, Jaybird's answer). .NET's explicit `(double)decimal` conversion lands on a neighbouring double (…409.92, node-firebird's answer), so even the conversion operator is a precision decision. `ErrorCode` here is the generic 335544321 that the libfbclient twins print, where Jaybird surfaced the more specific 335544779.

### Things to try

- Add `SET DECFLOAT ROUND CEILING` before a `SELECT CAST(1 AS DECFLOAT(16))/3*3` in either sample — the result becomes `1.000000000000001` (the doc's rounding-mode demo).
- Change the C++ raw-fetch query to `NUMERIC(4,2)` and `NUMERIC(9,2)`: `getType` steps down to `SQL_SHORT` (length 2) and `SQL_LONG` (4) — the backing integer widens with precision exactly as [described above](#exact-integers-and-scaled-numeric).
- Compute `SELECT CAST(1 AS DECFLOAT(16)) / 3` and the same in `DECFLOAT(34)` — 16 vs 34 significant digits of the same quotient.
- In the JS sample, sum a column of `NUMERIC(18,2)` cents in JS vs with `SUM()` server-side and watch the drift appear once totals pass 2⁵³.

### Debugging this in C++ (gdb)

With a [debug build of the engine](debugging-firebird.md):

```gdb
break ArithmeticNode::execute       # src/dsql/ExprNodes.cpp:2023 — every +,-,*,/ lands here
break ArithmeticNode::addDialect3   # ExprNodes.cpp:2169 — dialect-3 exact addition, scale math
break Firebird::Decimal128::add     # src/common/DecFloat.cpp:910 — DECFLOAT(34) addition (decNumber)
break Firebird::Decimal128::div     # DecFloat.cpp:934 — the division that traps or yields Infinity
break Firebird::Int128::overflow    # src/common/Int128.cpp:249 — fires on the INT128 max+1 step
```

`ArithmeticNode::addDialect3` receives the two operand descriptors; printing `desc1->dsc_dtype`/`dsc_scale` shows the scaled-integer alignment (matching scales before an int add) that makes `NUMERIC` exact. Inside `Decimal128::div` the `DecimalContext` destructor calls `checkForExceptions()` (`DecFloat.cpp:98`) — that is the exact point where the session's trap mask (this document's `SET DECFLOAT TRAPS`) decides between raising `isc_decfloat_divide_by_zero` and returning the `Infinity` the untrapped run prints. `Int128::overflow` raises the `isc_exception_integer_overflow` seen in the sample's output. See the [debugging guide](debugging-firebird.md) for running the sample embedded so these fire in-process.

## Further research

**Firebird**

- [`doc/sql.extensions/README.floating_point_types.md`](https://github.com/FirebirdSQL/firebird/blob/master/doc/sql.extensions/README.floating_point_types.md) — approximate vs decimal floating point, `FLOAT(p)`, `DECFLOAT(16/34)`; [`README.management_statements_psql.md`](https://github.com/FirebirdSQL/firebird/blob/master/doc/sql.extensions/README.management_statements_psql.md) — `SET DECFLOAT ROUND`/`TRAPS`; [`README.set_bind.md`](https://github.com/FirebirdSQL/firebird/blob/master/doc/sql.extensions/README.set_bind.md) — coercing `DECFLOAT`/`INT128` for older clients.
- The [SQL dialect and data types document](sql-dialect-and-types.md) for these types in the wider type system.

**PostgreSQL, MySQL, SQLite**

- PostgreSQL: [Numeric types](https://www.postgresql.org/docs/current/datatype-numeric.html) (arbitrary-precision `numeric`).
- MySQL: [Fixed-point (DECIMAL)](https://dev.mysql.com/doc/refman/8.4/en/fixed-point-types.html), [Floating-point](https://dev.mysql.com/doc/refman/8.4/en/floating-point-types.html), [Precision math](https://dev.mysql.com/doc/refman/8.4/en/precision-math.html); MariaDB's [DECIMAL](https://mariadb.com/kb/en/decimal/).
- SQLite: [Datatypes](https://sqlite.org/datatype3.html), [Floating point](https://sqlite.org/floatingpoint.html), the [decimal extension](https://sqlite.org/src/doc/trunk/ext/misc/decimal.c).

**Standards**

- [IEEE 754](https://en.wikipedia.org/wiki/IEEE_754) and [Decimal128](https://en.wikipedia.org/wiki/Decimal128_floating-point_format), and the [General Decimal Arithmetic](https://speleotrove.com/decimal/) specification behind DECFLOAT.
