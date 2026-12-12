# SQL Grammar and Parser Architecture

Before a database can run a query it must **parse** it — turn SQL text into a tree the engine can execute. This document looks at Firebird's SQL grammar and the parser built from it, provides a **full, regenerable Mermaid diagram of the grammar's rule graph** (with the generator script and a how-to), and compares Firebird's parser architecture with PostgreSQL, MySQL and SQLite.

It is a companion to the [main paper](README.md), whose [SQL translator (DSQL) section](README.md#sql-translator) describes the lexer → parser → code-generator pipeline this document zooms into, and to the [SQL dialect and data types document](sql-dialect-and-types.md), which covers *what* the grammar accepts rather than *how* it is structured.

**Table of Contents**

* [From SQL text to an execution tree](#from-sql-text-to-an-execution-tree)
* [Firebird's grammar: BtYacc, not plain Yacc](#firebirds-grammar-btyacc-not-plain-yacc)
* [Typing a ?: the parameter has no type of its own](#typing-a--the-parameter-has-no-type-of-its-own)
* [Every predicate is also a value](#every-predicate-is-also-a-value)
* [The grammar at the top level](#the-grammar-at-the-top-level)
* [The full grammar diagram](#the-full-grammar-diagram)
* [How to generate the diagram in Mermaid](#how-to-generate-the-diagram-in-mermaid)
* [Comparison: PostgreSQL, MySQL, SQLite](#comparison-postgresql-mysql-sqlite)
* [Discussion](#discussion)
* [Further research](#further-research)

## From SQL text to an execution tree

Every one of these databases runs the same conceptual pipeline — the one the [main paper](README.md#sql-translator) draws for Firebird:

```mermaid
flowchart LR
    SQL(["SQL text"]) --> LEX["lexer / tokenizer<br/>text → tokens"]
    LEX --> PARSE["parser<br/>tokens → tree (per the grammar)"]
    PARSE --> TREE["node tree / AST"]
    TREE --> GEN["code generator"]
    GEN --> OUT(["engine IR<br/>Firebird: BLR · SQLite: VDBE bytecode · PG/MySQL: plan tree"])
```

_Figure 1: The universal parse pipeline — a lexer feeds a grammar-driven parser, whose tree a code generator lowers to the engine's internal representation_

The **grammar** is the formal specification the parser is built from: a set of production rules saying, for example, that a `statement` is a `dml_statement` or a `ddl_statement`, that a `select` is a `select_expr` with optional clauses, and so on. All four databases write their grammar in a **parser-generator** input file and compile it to C; the interesting differences are *which generator* and *what the parser emits*.

## Firebird's grammar: BtYacc, not plain Yacc

Firebird's entire SQL grammar is a single Bison/Yacc-style file, [`src/dsql/parse.y`](https://github.com/FirebirdSQL/firebird/blob/master/src/dsql/parse.y) — **10,576 lines**, and (per the generator below) **608 nonterminal rules** and **542 terminal tokens**. But it is not compiled with GNU Bison; Firebird ships and uses **[BtYacc](https://github.com/FirebirdSQL/firebird/tree/master/extern/btyacc)** (*backtracking Yacc*), a Berkeley-Yacc derivative that adds **backtracking** to the usual LALR(1) parsing.

Why this matters: a plain LALR(1) parser must decide each reduction with only one token of lookahead, and SQL has constructs that genuinely need more context to disambiguate. `parse.y` carries **153 shift/reduce and 7 reduce/reduce conflicts** (recorded in the in-tree `parse-conflicts.txt`); backtracking lets the parser *try* an interpretation and unwind if it hits a dead end, so the grammar can express those constructs directly instead of being contorted to fit LALR(1). It is a pragmatic middle ground between a strict LALR(1) grammar (PostgreSQL, MySQL) and a hand-written recursive-descent parser (which some databases use for exactly this flexibility).

The parser's actions build a tree of **DSQL node objects** (`src/dsql/`), which the code generator then lowers to **BLR** — Firebird's stable, stored intermediate language (see the [wire-protocol](firebird-wire-protocol.md) and [architecture comparison](architecture-comparison.md#firebird-recap) for BLR's role).

## Typing a `?`: the parameter has no type of its own

A placeholder carries no type. `?` is not "an integer" or "a string" —
it is a hole, and the client must be told what to send before it can
send anything. Firebird decides that during the DSQL pass over the parse
tree (`PASS1_set_parameter_type`, `ExprNode::setParameterType`), and the
rule is worth stating because the obvious guess is wrong:

**the DESTINATION decides, not the neighbouring operand.** In `UPDATE t
SET nm = ? * 2` over a `NUMERIC(9,2)` column, the parameter is described
as that NUMERIC — not as the INTEGER the literal `2` would suggest.
The assignment's target descriptor is pushed *down* the expression tree,
through arithmetic, negation, function arguments and `CASE` branches
alike, until it reaches the hole. `SET d = ? + 1` over a DATE column
describes a DATE; `SET s = SUBSTRING(? FROM 1 FOR 2)` over a
`VARCHAR(20)` describes a VARCHAR(20).

Two nodes overrule what is pushed into them, and both are principled:

- a **CAST** types its own operand — `CAST(? AS VARCHAR(5))` is a
  VARYING(5) whatever it is assigned to, because the cast is the
  writer's explicit answer to this very question;
- **`COALESCE`** types its parameter from its *other arguments*, since
  the node's own descriptor is computed from them: `SET nm =
  COALESCE(?, 0)` describes a plain INTEGER even when `nm` is a
  NUMERIC(9,2), where `SET nm = CASE WHEN … THEN ? ELSE 0 END` describes
  the NUMERIC. The asymmetry is one line of code each:
  [`ValueIfNode::setParameterType`](extern/firebird/src/dsql/ExprNodes.cpp#L14105)
  forwards the pushed descriptor to both branches, while
  [`CoalesceNode::setParameterType`](extern/firebird/src/dsql/ExprNodes.cpp#L3891)
  simply `return false` — it declines what is offered, and the node's
  own `make()` supplies the type instead.

Where nothing can decide, the statement is rejected rather than guessed
at: `SELECT ? + 1 FROM t` is `-804, Data type unknown`, and so is
`COALESCE(?, ?)`. That refusal is the same instinct as the rest of the
type system — [strict, not coercive](sql-dialect-and-types.md#typing-philosophy-strict-vs-dynamic).

One more thing the input SQLDA carries: **a parameter inherits the
nullability of the column that types it.** `WHERE id = ?` over an `id
INTEGER NOT NULL` announces the parameter NOT NULL; the same `?` against
a nullable column is nullable; one typed by a CAST — by no column at all
— is nullable. Nullability is derived from the metadata rather than
stored in the descriptor (`DSC_nullable` is explicitly "not stored",
`dsc_pub.h`), which is why it follows the column and not the expression
around it.

All of this is visible without writing a client: `SET SQLDA_DISPLAY ON`
in isql prints the input message for a statement it cannot then execute,
which makes every rule above directly measurable.

## Every predicate is also a value

Firebird's grammar has no separate "condition" category that only a
`WHERE` may hold. A predicate is a **boolean expression**, so anywhere a
value goes, a test can go:

```sql
SELECT id, CASE WHEN name STARTING WITH 'a' THEN 1 ELSE 0 END FROM t;
SELECT id, (name CONTAINING 'ppl') AS matched FROM t;
```

This is easy to lose in a reimplementation, and
[fire-crab](firebird-rust-conversion.md) lost it in an instructive way.
It grew **two** expression parsers — a token-based one for predicates
and a character-based one for the select list and the DML value surface
— and only the first learned `STARTING WITH`, `CONTAINING` and
`SIMILAR TO`. Every other predicate (comparisons, `LIKE`, `BETWEEN`,
`IN`, `IS NULL`, `EXISTS`, `IS DISTINCT FROM`) had been taught to both,
so the gap was invisible until someone wrote one of those three inside
a `CASE`: the same test answered in a `WHERE` and refused as a value.

Two things make the trap durable. The first is that the three keywords
are not reserved — `STARTING`, `CONTAINING` and `SIMILAR` are all legal
column names, which is why the parser has to recognise them by *text*
rather than by token, and why an optional `NOT` before them needs its
own lookahead. The second is that a duplicated grammar diverges
silently: nothing fails to compile when one half of it knows a
production the other does not. The lesson generalises past this engine
— *if a language says predicates are values, one parser has to own that
rule, or the two copies will drift.*

## The grammar at the top level

The rule graph rooted at `statement`, expanded two levels (generated by the script below — this is real output, not hand-drawn):

```mermaid
%% Firebird SQL grammar — 'statement' to depth 2
%% generated by tools/grammar_to_mermaid.py from Firebird's src/dsql/parse.y
flowchart LR
    r_statement["statement"]
    r_dml_statement["dml_statement"]
    r_ddl_statement["ddl_statement"]
    r_tra_statement["tra_statement"]
    r_mng_statement["mng_statement"]
    r_statement --> r_dml_statement
    r_statement --> r_ddl_statement
    r_statement --> r_tra_statement
    r_statement --> r_mng_statement
    r_dml_statement --> r_delete["delete"]
    r_dml_statement --> r_insert["insert"]
    r_dml_statement --> r_merge["merge"]
    r_dml_statement --> r_exec_procedure["exec_procedure"]
    r_dml_statement --> r_call["call"]
    r_dml_statement --> r_exec_block["exec_block"]
    r_dml_statement --> r_select["select"]
    r_dml_statement --> r_update["update"]
    r_dml_statement --> r_update_or_insert["update_or_insert"]
    r_dml_statement --> r_using["using"]
    r_ddl_statement --> r_alter["alter"]
    r_ddl_statement --> r_comment["comment"]
    r_ddl_statement --> r_create["create"]
    r_ddl_statement --> r_create_or_alter["create_or_alter"]
    r_ddl_statement --> r_declare["declare"]
    r_ddl_statement --> r_drop["drop"]
    r_ddl_statement --> r_grant["grant"]
    r_ddl_statement --> r_recreate["recreate"]
    r_ddl_statement --> r_revoke["revoke"]
    r_ddl_statement --> r_set_statistics["set_statistics"]
    r_tra_statement --> r_set_transaction["set_transaction"]
    r_tra_statement --> r_savepoint["savepoint"]
    r_tra_statement --> r_commit["commit"]
    r_tra_statement --> r_rollback["rollback"]
    r_mng_statement --> r_set_debug_option["set_debug_option"]
    r_mng_statement --> r_set_decfloat_round["set_decfloat_round"]
    r_mng_statement --> r_set_decfloat_traps["set_decfloat_traps"]
    r_mng_statement --> r_session_statement["session_statement"]
    r_mng_statement --> r_set_role["set_role"]
    r_mng_statement --> r_session_reset["session_reset"]
    r_mng_statement --> r_set_time_zone["set_time_zone"]
    r_mng_statement --> r_set_bind["set_bind"]
    r_mng_statement --> r_set_optimize["set_optimize"]
    r_mng_statement --> r_set_search_path["set_search_path"]
```

_Figure 2: The top of the Firebird grammar — `statement` branches into DML, DDL, transaction and session-management statements (auto-generated, depth 2)_

The four branches map exactly to the code in `parse.y` (`statement : dml_statement | ddl_statement | tra_statement | mng_statement`), and each expands further: `dml_statement` into the ten DML forms, `ddl_statement` into the DDL verbs, and so on. Node ids are prefixed `r_` so rule names that clash with Mermaid keywords (`call`, `end`, `class`, …) render safely.

## The full grammar diagram

The complete rule graph — all **608 rules and 1,083 edges** — is generated to a Mermaid file and committed here:

- **[`diagrams/firebird-grammar-full.mmd`](diagrams/firebird-grammar-full.mmd)** — the entire Firebird SQL grammar as one Mermaid `flowchart`.

A word of honesty about scale: at 1,083 edges this diagram is **too dense for GitHub's inline Mermaid renderer** (which caps diagram complexity), so it will not draw in the browser preview. It is meant to be rendered locally — with [`@mermaid-js/mermaid-cli`](https://github.com/mermaid-js/mermaid-cli) to SVG/PNG, or converted to Graphviz — where it becomes a navigable map of the whole grammar. For reading in the browser, generate a focused sub-graph rooted at whatever rule you care about (next section). A smaller, always-renderable top-level file is also committed: [`diagrams/firebird-grammar-top.mmd`](diagrams/firebird-grammar-top.mmd) (the source of Figure 2).

## How to generate the diagram in Mermaid

The diagrams above are produced by a small, dependency-free Python script committed in this repo, [`tools/grammar_to_mermaid.py`](tools/grammar_to_mermaid.py). It reads `parse.y` from the `extern/firebird` submodule, extracts the nonterminal rule graph (stripping C action blocks, comments and character literals so `;` correctly terminates each rule), and emits a Mermaid `flowchart`. It is fully reproducible — re-run it after any grammar change and the diagram updates.

**Prerequisites:** Python 3 and the Firebird submodule checked out:

```sh
git submodule update --init extern/firebird
```

**Generate the diagrams:**

```sh
# grammar size (rules, tokens, edges, most-connected rules)
python3 tools/grammar_to_mermaid.py --stats

# readable top-level view (Figure 2): the `statement` rule, depth 2
python3 tools/grammar_to_mermaid.py --root statement --depth 2 > diagrams/firebird-grammar-top.mmd

# a focused sub-graph rooted anywhere — e.g. the SELECT sublanguage
python3 tools/grammar_to_mermaid.py --root select_expr --depth 3 > diagrams/select.mmd

# the entire grammar (huge; render locally, not on GitHub)
python3 tools/grammar_to_mermaid.py --full > diagrams/firebird-grammar-full.mmd
```

**Render a `.mmd` file to an image** (for the full graph, which the browser won't draw):

```sh
npx @mermaid-js/mermaid-cli -i diagrams/firebird-grammar-full.mmd -o grammar.svg
```

To embed a generated sub-graph in Markdown, paste the file's contents inside a ` ```mermaid ` fence (as Figure 2 does). The script's `--root`/`--depth`/`--direction`/`--full` options are documented in its `--help`.

## Comparison: PostgreSQL, MySQL, SQLite

All four separate a lexer from a grammar-driven parser, but they differ in the generator they use and in what the parser produces.

| Aspect | **Firebird** | **PostgreSQL** | **MySQL** | **SQLite** |
|---|---|---|---|---|
| Grammar file | [`src/dsql/parse.y`](https://github.com/FirebirdSQL/firebird/blob/master/src/dsql/parse.y) | [`src/backend/parser/gram.y`](https://github.com/postgres/postgres/blob/master/src/backend/parser/gram.y) | [`sql/sql_yacc.yy`](https://github.com/mysql/mysql-server/blob/trunk/sql/sql_yacc.yy) | [`src/parse.y`](https://github.com/sqlite/sqlite/blob/master/src/parse.y) |
| Parser generator | **BtYacc** (backtracking Yacc) | **GNU Bison** (LALR) | **GNU Bison** (LALR) | **[Lemon](https://sqlite.org/lemon.html)** (SQLite's own) |
| Parsing algorithm | LALR(1) **+ backtracking** | LALR(1) | LALR(1) | LALR(1) |
| Lexer / tokenizer | Hand-written | flex (`scan.l`) | Hand-written (`sql_lex.cc`) | Hand-written |
| Parser output | DSQL node tree → **BLR** | Raw parse tree → analyzed tree | Parse tree (`Parse_tree_root`) | **VDBE bytecode** (via actions) |
| Reentrant / thread-safe | Yes | Yes (`%pure-parser`) | Yes | **Yes** (Lemon is by design) |
| Grammar size (rules) | ~608 nonterminals | ~1,000+ | ~1,600+ | ~350 |
| Notable trait | Backtracking resolves ambiguity | Large, standard-tracking | Very large, many extensions | Tiny, generated by a bespoke tool |

## Discussion

**Three of the four use a Yacc-family generator; SQLite rolled its own.** Firebird (BtYacc), PostgreSQL and MySQL (both Bison) all descend from the same Yacc lineage and write recognisably similar `.y` grammars. SQLite is the outlier: D. Richard Hipp wrote **[Lemon](https://sqlite.org/lemon.html)** specifically for SQLite — it is reentrant by construction, avoids Yacc's global state, produces a smaller and faster parser, and (fittingly for SQLite) has no external build dependency. This mirrors SQLite's whole philosophy of owning a small, self-contained toolchain rather than depending on the ecosystem (see the [embedded comparison](embedded-architecture-comparison.md)).

**Firebird's backtracking is the distinctive middle path.** Plain LALR(1) grammars (PostgreSQL, MySQL) must be carefully massaged to remove ambiguity, sometimes splitting rules or deferring decisions to semantic analysis; a hand-written recursive-descent parser can look arbitrarily far ahead but must be maintained by hand. Firebird's BtYacc keeps a declarative Yacc grammar *and* gets multi-token disambiguation via backtracking — the 153 shift/reduce conflicts it tolerates would be a problem in a strict LALR(1) build but are handled by trying and unwinding. It is a lesser-known but elegant answer to SQL's inherent grammar ambiguities.

**What the parser emits reveals the engine.** Firebird lowers to **BLR**, a *stored, stable* intermediate language (procedures are kept as BLR), and SQLite lowers straight to **VDBE bytecode** — both are true compiler back-ends producing a durable IR, which is why both have such compiler-like pipelines (a point the [architecture comparison](architecture-comparison.md#sqlite) also makes). PostgreSQL and MySQL instead build in-memory parse trees that are analyzed, rewritten and planned but never serialized to an external language. The grammar is the front door; what comes out of it is the clearest signal of how each engine is built.

## Hands-on: samples, tests and debugging

### C++ sample — [`samples/cpp/parser_errors.cpp`](samples/cpp/parser_errors.cpp)

The sample drives the parser this document describes from the client side, through `IAttachment::prepare` — every string it sends lands in `Parser::parse()` over the BtYacc-generated tables from `parse.y`. It shows four things: a **dynamic-SQL placeholder** (`?`) coming back as a typed input parameter (the parser builds the parameter node, the semantic pass resolves its type from the column — `sqltype=500` is `SQL_SHORT`, matching `EMP_NO`); the token `FIRST` accepted in **two grammatical roles** — the row-limit clause `SELECT FIRST 1 ...` and a plain column name — the kind of keyword/identifier ambiguity the [backtracking grammar](#firebirds-grammar-btyacc-not-plain-yacc) absorbs instead of reserving the word; two **syntax errors** whose status vectors carry the offending token with its exact line and column; and a **semantic error** (unknown column) proving position tracking survives past the parse into the DSQL pass. Everything runs read-only against the stock `employee` database.

```sh
cmake -B build samples && cmake --build build
./build/parser_errors            # default: inet://localhost/employee
```

Verified output:

```text
---- SELECT first_name FROM employee WHERE emp_no = ?
  parsed OK: type=SELECT, input params=1, output columns=1
    param 0: sqltype=500, length=2
---- SELECT FIRST 1 emp_no FROM employee
  parsed OK: type=SELECT, input params=0, output columns=1
---- SELECT first FROM (SELECT 1 AS first FROM rdb$database)
  parsed OK: type=SELECT, input params=0, output columns=1
---- SELEC 1 FROM rdb$database
  prepare failed:
Dynamic SQL Error
-SQL error code = -104
-Token unknown - line 1, column 1
-SELEC
---- SELECT emp_no
FROM employee
WHERE ORDER BY 1
  prepare failed:
Dynamic SQL Error
-SQL error code = -104
-Token unknown - line 3, column 7
-ORDER
---- SELECT frst_name
FROM employee
  prepare failed:
Dynamic SQL Error
-SQL error code = -206
-Column unknown
-"FRST_NAME"
-At line 1, column 8
```

### fb-cpp sample — [`samples/fb-cpp/parser_errors.cpp`](samples/fb-cpp/parser_errors.cpp)

The same six strings fed to the parser through [fb-cpp](https://github.com/asfernandes/fb-cpp) (vendored at [`extern/fb-cpp`](extern/fb-cpp)), the modern C++20 wrapper over the OO API. Here "prepare" is just constructing a `Statement` — fb-cpp prepares in the constructor and always prefetches metadata, so a successful parse hands back ready-made `Descriptor` vectors (`getInputDescriptors()`, `getOutputDescriptors()`: type, length, name per parameter and column) instead of manual `IMessageMetadata` calls, and a failed parse throws a typed `DatabaseException` whose `what()` carries the fully formatted status chain, `getErrors()` the raw status vector, and `getErrorCode()` the first gds code.

```sh
cmake -B build samples && cmake --build build   # needs libboost-dev + libboost-filesystem-dev
./build/fbcpp_parser_errors
```

Verified: the parser facts are identical to the OO-API run — `sqltype=500, length=2` for the `?` parameter, both `FIRST` roles parse OK, `Token unknown - line 1, column 1` / `line 3, column 7`, and `Column unknown "FRST_NAME" At line 1, column 8` — with the typed layer adding structure the OO sample had to format by hand: each failure reports `getErrorCode()=335544569` (`isc_dsql_error`) and a decoded status vector (4 gds codes, 1 string, 3 numbers for the syntax errors; 5 gds codes for the semantic one, the extra code being the deeper `-206` chain).

### JavaScript sample — [`samples/nodejs/parser_errors.js`](samples/nodejs/parser_errors.js)

The same six statements through node-firebird (`cd samples/nodejs && node parser_errors.js`). The driver has no separate prepare step — each `query()` allocates, prepares and executes in one round trip — but the parser's status vector travels back over the [wire protocol](firebird-wire-protocol.md) unchanged, so the identical `Token unknown - line 3, column 7 / ORDER` report surfaces as the JavaScript error message. Successful parses are shown by the rows they return (`SELECT FIRST 1 emp_no` → `EMP_NO=2`), including the parameterised query executed with `[2]` bound to the `?`.

To *see* the grammar the parser is running, the repo's [`tools/grammar_to_mermaid.py`](tools/grammar_to_mermaid.py) (the [generator section](#how-to-generate-the-diagram-in-mermaid) above) renders any rule's neighbourhood — `--root select_expr --depth 3` maps exactly the sublanguage these statements exercise.

### Rust sample — [`samples/rust/src/bin/parser_errors.rs`](samples/rust/src/bin/parser_errors.rs)

The same six strings through [rsfbclient](https://github.com/fernandobatels/rsfbclient), Rust's Firebird client (`cd samples/rust && cargo run --bin parser_errors`). Like the node-firebird twin it has no prepare-only step — each `tr.query(sql, params)` prepares and executes in one call — so the C++ run's "input params / output columns" report is not reproduced (the driver's `describe_statement()` could supply it; the twin does not use it); successful parses show themselves through the rows they return instead, walked generically as `Vec<Row>` with each column's `name` printed alongside its value. What survives fully intact is the error channel: the status vector rides back through libfbclient and `FbError`'s `Display` carries every line of it, prefixed with the driver's own `sql error -104:` summary line.

Verified: the three good parses return `FIRST_NAME=Robert` for `?` bound to 2, `EMP_NO=2` for the row-limit `FIRST`, and `FIRST=1` for `FIRST` as a column name; the failures print `sql error -104: ... Token unknown - line 1, column 1 / SELEC`, `Token unknown - line 3, column 7 / ORDER`, and `sql error -206: ... Column unknown "FRST_NAME" At line 1, column 8` — the same tokens, lines and columns as all three other runs, byte for byte after the driver's summary prefix.

### Free Pascal sample — [`samples/fpc/parser_errors.pas`](samples/fpc/parser_errors.pas)

The same six statements through [fbintf](https://github.com/MWASoftware/fbintf) (vendored at [`extern/fbintf`](extern/fbintf)), MWA Software's Firebird Pascal API — the layer under IBX (`make -C samples/fpc bin/parser_errors && samples/fpc/bin/parser_errors`). Where node-firebird and rsfbclient fold prepare into execute, fbintf restores the C++ run's shape: `IAttachment.Prepare` is a genuine prepare-only step returning an `IStatement` whose `GetSQLStatementTypeName`, `SQLParams` and `MetaData` expose the parsed statement's type, typed input parameters and output columns without executing anything. The failure channel is richer too — a failed prepare raises `EIBInterBaseError` whose `Message` is the formatted status vector, and, the fbintf-specific move, `E.Status.CheckStatusVector([...])` still tests the unformatted vector positionally for specific gds codes, so code can tell `isc_dsql_token_unk_err` (syntax) from `isc_dsql_field_err` (semantic) programmatically; only the numeric line/column arguments stay out of reach, pre-formatted into the message text.

Verified: the `?` in `WHERE emp_no = ?` comes back as `param 0: SQL_SHORT, length=2` on a parsed-but-never-executed statement, both `FIRST` roles parse OK, and the failures report `Token unknown - line 1, column 1 / SELEC`, `Token unknown - line 3, column 7 / ORDER` and `Column unknown "FRST_NAME" At line 1, column 8` — the same tokens, lines and columns as the other three runs — with `CheckStatusVector` confirming `isc_dsql_token_unk_err` on both syntax errors and `isc_dsql_field_err` on the semantic one.

### Python sample — [`samples/python/parser_errors.py`](samples/python/parser_errors.py)

The same six statements through [firebird-driver](https://github.com/FirebirdSQL/python3-driver), the FirebirdSQL project's own Python driver, which drives libfbclient's OO API through ctypes (`python3 samples/python/parser_errors.py`). Like fbintf and unlike the two wire-protocol drivers, it has a genuine prepare-only step — `cursor.prepare(sql)` returns a `Statement` whose `type` is a `StatementType` enum — but its public surface describes only *output* columns (`cursor.description`, after execute); the `?` parameter's descriptor is read from the OO API's `IMessageMetadata` that the driver wraps (`stmt._istmt.get_input_metadata()`), which the sample does openly as the one reach past the public API. The failure channel is the richest of the dynamic-language twins: `DatabaseError` carries the formatted status vector as its text, `sqlcode`, and the raw `gds_codes` tuple, so the sample tells `isc_dsql_token_unk_err` (syntax) from `isc_dsql_field_err` (semantic) programmatically, as fbintf's `CheckStatusVector` does.

Verified: the `?` comes back as `param 0: sqltype=500 (SHORT), length=2` on a never-executed statement, both `FIRST` roles parse OK, and the failures report `Token unknown - line 1, column 1 / SELEC` and `Token unknown - line 3, column 7 / ORDER` (classified *syntax*, sqlcode -104) and `Column unknown "FRST_NAME" At line 1, column 8` (classified *semantic*, sqlcode -206) — the same tokens, lines and columns as every other run.

### Go sample — [`samples/go/parser_errors/main.go`](samples/go/parser_errors/main.go)

The same six statements through [firebirdsql](https://github.com/nakagami/firebirdsql), a pure-Go implementation of the wire protocol behind `database/sql` (`cd samples/go && go run ./parser_errors`). It sits between the two camps: `db.Prepare` *is* a genuine prepare-only step — the driver sends `op_prepare_statement` immediately, so the three bad strings fail in `Prepare` without anything executing — but it publishes nothing the prepare response describes: `driver.Stmt.NumInput()` returns `-1`, and there is no statement type or input descriptor, so the C++ run's `sqltype=500` for the `?` is out of reach. The good statements are therefore executed (the `?` bound to `2`) and described through `rows.ColumnTypes()` — name, the driver's type name (`SHORT`, `VARYING`, `LONG`) and its *display* length, `6` for a `SMALLINT` rather than the 2-byte wire length. The error channel is the strong part: a failed prepare returns `*firebirdsql.FbError` with the formatted status vector (one entry per line, without isql's leading dashes), `SQLCode` and the raw `GDSCodes`, which the sample searches for `isc_dsql_token_unk_err` or `isc_dsql_field_err` to tell syntax from semantics, as the Python and fbintf twins do.

Verified output:

```text
---- SELECT first_name FROM employee WHERE emp_no = ?
  parsed OK: bound args=1, output columns=1
    column 0: FIRST_NAME VARYING(15) = Robert
---- SELECT FIRST 1 emp_no FROM employee
  parsed OK: bound args=0, output columns=1
    column 0: EMP_NO SHORT(6) = 2
---- SELECT first FROM (SELECT 1 AS first FROM rdb$database)
  parsed OK: bound args=0, output columns=1
    column 0: FIRST LONG(11) = 1
---- SELEC 1 FROM rdb$database
  prepare failed (syntax; sqlcode -104):
Dynamic SQL Error
SQL error code = -104
Token unknown - line 1, column 1
SELEC
---- SELECT emp_no
FROM employee
WHERE ORDER BY 1
  prepare failed (syntax; sqlcode -104):
Dynamic SQL Error
SQL error code = -104
Token unknown - line 3, column 7
ORDER
---- SELECT frst_name
FROM employee
  prepare failed (semantic; sqlcode -206):
Dynamic SQL Error
SQL error code = -206
Column unknown
"FRST_NAME"
At line 1, column 8
done.
```

### Java sample — [`samples/java/src/main/java/fbsamples/ParserErrors.java`](samples/java/src/main/java/fbsamples/ParserErrors.java)

The same six statements through [Jaybird](https://github.com/FirebirdSQL/jaybird), the FirebirdSQL project's JDBC driver, on its default pure-Java wire protocol (`cd samples/java && mvn -q compile exec:exec -Dsample=ParserErrors`). It is the wire-protocol driver that closes the Go section's gap: `prepareStatement` is a genuine prepare-only step, *and* it publishes what the prepare response describes — `FirebirdPreparedStatement.getStatementType()` returns the `isc_info_sql_stmt_*` code, and `ParameterMetaData` describes the `?` as `SMALLINT` in JDBC terms (`java.sql.Types.SMALLINT`, precision 5) rather than the raw `sqltype=500, length=2`. The error channel is shaped differently from every other twin: Jaybird flattens the status vector into one `SQLException` whose message joins the items with `; `, and picks the *most specific* gds code for `getErrorCode()` — `335544634` (`isc_dsql_token_unk_err`) or `335544578` (`isc_dsql_field_err`), where fb-cpp reports the outer `isc_dsql_error` — with the SQLSTATE to match (`42000` for syntax, `42S22` for an unknown column). The unflattened vector is still there: the exception's *cause* is an `FBSQLExceptionInfo` chain with one entry per status-vector item, each with its own gds code.

Verified output (excerpt):

```text
---- SELECT first_name FROM employee WHERE emp_no = ?
  parsed OK: type=SELECT, input params=1, output columns=1
    param 0: SMALLINT (java.sql.Types 5), precision=5
---- SELECT FIRST 1 emp_no FROM employee
  parsed OK: type=SELECT, input params=0, output columns=1
---- SELECT first FROM (SELECT 1 AS first FROM rdb$database)
  parsed OK: type=SELECT, input params=0, output columns=1
---- SELEC 1 FROM rdb$database
  prepare failed (syntax; SQLState 42000, gds 335544634):
Dynamic SQL Error; SQL error code = -104; Token unknown - line 1, column 1; SELEC [SQLState:42000, ISC error code:335544634]
  status-vector gds codes: 335544569 335544436 335544634 335544382
---- SELECT frst_name
FROM employee
  prepare failed (semantic; SQLState 42S22, gds 335544578):
Dynamic SQL Error; SQL error code = -206; Column unknown; "FRST_NAME"; At line 1, column 8 [SQLState:42S22, ISC error code:335544578]
  status-vector gds codes: 335544569 335544436 335544578 335544382 336397208
```

The `WHERE ORDER BY 1` case (omitted above) reports `Token unknown - line 3, column 7; ORDER` with the same four codes as `SELEC`.

### C# sample — [`samples/csharp/Samples/ParserErrors.cs`](samples/csharp/Samples/ParserErrors.cs)

The same six statements through [FirebirdClient](https://github.com/FirebirdSQL/NETProvider), the FirebirdSQL project's ADO.NET provider, on its default managed (pure C#) wire protocol (`cd samples/csharp && dotnet run -- ParserErrors`). `FbCommand.Prepare()` is a genuine prepare-only step, and `ExecuteReader(CommandBehavior.SchemaOnly)` turns the prepare response's *output* descriptors into a schema table without executing anything (verified separately: a `SchemaOnly` read of `NEXT VALUE FOR` leaves the sequence untouched) — so `EMP_NO` comes back as `SmallInt size=2`, the C++ run's 2-byte `SQL_SHORT`. What the provider keeps internal is the *input* side: there is no public statement type and no descriptor for the `?` (the sample can only add an untyped slot for it), so here it sits with the Go twin, short of Jaybird's `ParameterMetaData`. The error channel goes the other way and is the most literal of all the twins: `FbException.Errors` is the status vector item by item — gds codes *and* the `isc_arg_number` arguments as bare numbers (string arguments arrive as `0`, and the provider appends a final entry carrying the formatted text) — so the sample tells `isc_dsql_token_unk_err` from `isc_dsql_field_err` and reads the token's line and column as integers, where fbintf could only find them pre-formatted in the message. `ErrorCode` is the outer `isc_dsql_error` (`335544569`, as in fb-cpp, not Jaybird's most-specific code), and `SQLSTATE` is `42000` for both kinds.

Verified output (excerpt):

```text
---- SELECT first_name FROM employee WHERE emp_no = ?
  parsed OK: bound slots=1, output columns=1
    column 0: FIRST_NAME VarChar size=15
---- SELECT FIRST 1 emp_no FROM employee
  parsed OK: bound slots=0, output columns=1
    column 0: EMP_NO SmallInt size=2
---- SELECT first FROM (SELECT 1 AS first FROM rdb$database)
  parsed OK: bound slots=0, output columns=1
    column 0: FIRST Integer size=4
---- SELEC 1 FROM rdb$database
  prepare failed (syntax; SQLSTATE 42000, gds 335544569):
Dynamic SQL Error
SQL error code = -104
Token unknown - line 1, column 1
SELEC
  Errors[].Number: 335544569 335544436 -104 335544634 1 1 335544382 0 335544569
  position from the vector: line 1, column 1
---- SELECT frst_name
FROM employee
  prepare failed (semantic; SQLSTATE 42000, gds 335544569):
Dynamic SQL Error
SQL error code = -206
Column unknown
"FRST_NAME"
At line 1, column 8
  Errors[].Number: 335544569 335544436 -206 335544578 335544382 0 336397208 1 8 335544569
  position from the vector: line 1, column 8
```

The `WHERE ORDER BY 1` case (omitted above) reports `Token unknown - line 3, column 7 / ORDER`, and the vector yields `line 3, column 7`.

### Things to try

- Feed the C++ sample a statement using a *reserved* word as an identifier (`SELECT order FROM rdb$database`) and compare with the non-reserved `FIRST` case; the token lists at the top of [`parse.y`](https://github.com/FirebirdSQL/firebird/blob/master/src/dsql/parse.y) explain the difference.
- Add a statement with an unclosed quoted string or `/* comment` — lexer errors report positions too, but different ones (`Unexpected end of command`).
- Move the syntax error deeper into a long statement and watch the column number track it; then put two errors in one statement and confirm only the first is reported — the parse aborts at the first dead end even a backtracking parser cannot recover from.
- Run `python3 tools/grammar_to_mermaid.py --root delete --depth 2` and follow the diagram while stepping the equivalent SQL through the debugger below.

### Debugging this in C++ (gdb)

With a [debug build of the engine](debugging-firebird.md), the whole pipeline of this document is a handful of breakpoints:

```gdb
break Jrd::prepareStatement       # src/dsql/dsql.cpp:519 — DSQL entry: text + dialect in hand
break Jrd::Parser::parse          # src/dsql/Parser.cpp:121 — wraps the BtYacc-generated dsql_yyparse
break Jrd::Parser::yylexAux       # src/dsql/Parser.cpp:395 — the hand-written lexer, one token per call
break Jrd::Parser::yyerror_detailed  # src/dsql/Parser.cpp:1260 — builds "Token unknown - line N, column M"
```

`yylexAux` fires once per token — stepping through it on `SELEC 1 ...` shows the lexer happily returning `SELEC` as a plain identifier token; it is the *parser* that rejects it, landing in `yyerror_detailed` where `posn`'s first line/column pair becomes the numbers in the sample's output. On the `FIRST`-as-column statement, watch `parse()` return successfully despite the grammar conflicts: the backtracking machinery has tried and unwound the FIRST-clause interpretation. A breakpoint on `Jrd::PAR_error` (`src/jrd/par.cpp:854`) marks the *other* parser — the BLR parser of [blr-intermediate-language.md](blr-intermediate-language.md) — and never fires for these pure syntax errors, a clean demonstration that DSQL and JRD are separate layers. The [debugging guide](debugging-firebird.md) shows how to attach so these engine-side breakpoints land in the same process as the sample (embedded) or in the server.

## Further research

**Firebird**

- [`src/dsql/parse.y`](https://github.com/FirebirdSQL/firebird/blob/master/src/dsql/parse.y) — the complete SQL grammar; [`extern/btyacc/`](https://github.com/FirebirdSQL/firebird/tree/master/extern/btyacc) — the backtracking Yacc it is built with; [`src/dsql/`](https://github.com/FirebirdSQL/firebird/tree/master/src/dsql) — the DSQL node classes and the BLR code generator.
- [`tools/grammar_to_mermaid.py`](tools/grammar_to_mermaid.py) — the diagram generator; [`diagrams/`](diagrams/) — the generated `.mmd` files.
- The [main paper's SQL translator section](README.md#sql-translator) for the lexer/parser/code-generator pipeline in context.

**PostgreSQL, MySQL, SQLite**

- PostgreSQL: [`gram.y`](https://github.com/postgres/postgres/blob/master/src/backend/parser/gram.y) (Bison) and `scan.l` (flex).
- MySQL: [`sql_yacc.yy`](https://github.com/mysql/mysql-server/blob/trunk/sql/sql_yacc.yy) (Bison).
- SQLite: [`parse.y`](https://github.com/sqlite/sqlite/blob/master/src/parse.y) and [The Lemon Parser Generator](https://sqlite.org/lemon.html).

**Tools**

- [GNU Bison](https://www.gnu.org/software/bison/), [flex](https://westes.github.io/flex/manual/), [Lemon](https://sqlite.org/lemon.html), [`@mermaid-js/mermaid-cli`](https://github.com/mermaid-js/mermaid-cli) for rendering the full graph.
