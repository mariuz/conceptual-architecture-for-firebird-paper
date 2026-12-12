//! types.rs — the SQL type system as seen through rsfbclient.
//!
//! The rsfbclient twin of ../cpp/types.cpp.  The C++ sample reads the
//! SQL_* wire code of every column straight from IMessageMetadata; the
//! story here is what a driver *makes* of those codes.  rsfbclient folds
//! the whole wire onto twelve SqlType variants — SMALLINT/INTEGER/BIGINT
//! all become Integer(i64), a scaled NUMERIC an exact Decimal(FixedDecimal),
//! both floats Floating(f64), CHAR and VARCHAR both Text.  Of the FB4
//! types, INT128 has its own variant (Int128(i128)); DECFLOAT and the
//! WITH TIME ZONE family have none, so the driver asks for them as
//! VARCHAR and they arrive as Text — exact, zone name included, but a
//! string.  An explicit CAST to VARCHAR on the server yields the same
//! rendering, by the engine's own CVT rules.
//! The domain's CHECK constraint fires server-side either way, surfacing
//! as a typed FbError::Sql with its sqlcode.
//! See ../../sql-dialect-and-types.md.
//!
//! Run (see ../README.md):  cargo run --bin types

use fb_handson_rust::{col_text, connect};
use rsfbclient::{prelude::*, FbError, Row, SimpleTransaction, SqlType};

/// The SqlType variant a column landed in, with its value.
fn variant(v: &SqlType) -> String {
    match v {
        SqlType::Text(s) => format!("Text({:?})", s),
        SqlType::TextBlob(s) => format!("TextBlob({:?})", s),
        SqlType::Integer(i) => format!("Integer({}_i64)", i),
        SqlType::Int128(i) => format!("Int128({}_i128)", i),
        SqlType::Floating(f) => format!("Floating({}_f64)", f),
        SqlType::Decimal(d) => format!("Decimal({})", d),
        SqlType::Timestamp(t) => format!("Timestamp({})", t),
        SqlType::Boolean(b) => format!("Boolean({})", b),
        SqlType::Binary(b) => format!("Binary({} bytes)", b.len()),
        SqlType::Octets(b) => format!("Octets({} bytes)", b.len()),
        SqlType::Array(id) => format!("Array({:#x})", id.as_u64()),
        SqlType::Null => "Null".into(),
    }
}

fn main() -> Result<(), FbError> {
    let mut conn = connect("types")?;
    let cfg = TransactionConfiguration::default();

    // -- 1. The coarse mapping: ten declared types, seven of the twelve variants.
    //       SMALLINT/INTEGER/BIGINT all arrive as Integer(i64); NUMERIC as
    //       Decimal; DOUBLE as Floating(f64); CHAR and VARCHAR as Text.
    println!("declared type      -> SqlType variant the driver delivers");
    println!("-----------------     --------------------------------------");
    {
        let mut tra = SimpleTransaction::new(&mut conn, cfg)?;
        let decls = [
            "SMALLINT",
            "INTEGER",
            "BIGINT",
            "NUMERIC(9,2)",
            "DOUBLE PRECISION",
            "CHAR(3)",
            "VARCHAR(5)",
            "BOOLEAN",
            "TIMESTAMP",
            "INTEGER (NULL)",
        ];
        let row: Option<Row> = tra.query_first(
            "SELECT CAST(1 AS SMALLINT), CAST(2 AS INTEGER), CAST(3 AS BIGINT), \
             CAST(4.50 AS NUMERIC(9,2)), CAST(5.5 AS DOUBLE PRECISION), \
             CAST('abc' AS CHAR(3)), CAST('vc' AS VARCHAR(5)), \
             TRUE, LOCALTIMESTAMP, CAST(NULL AS INTEGER) \
             FROM RDB$DATABASE",
            (),
        )?;
        let row = row.unwrap();
        for (decl, col) in decls.iter().zip(&row.cols) {
            println!("{:<18} -> {}", decl, variant(&col.value));
        }
        tra.commit()?;
    }

    // -- Idempotent cleanup.  Each drop commits on its own: DDL is partly
    //    deferred to commit time, so DROP DOMAIN's dependency check must
    //    run after the table drop is actually committed.
    for sql in ["DROP TABLE showcase", "DROP DOMAIN d_email"] {
        let mut t = SimpleTransaction::new(&mut conn, cfg)?;
        if t.execute(sql, ()).is_ok() {
            t.commit()?;
        } else {
            t.rollback()?;
        }
    }

    // -- DDL: the same domain and showcase table as the C++ twin.
    {
        let mut ddl = SimpleTransaction::new(&mut conn, cfg)?;
        ddl.execute(
            "CREATE DOMAIN d_email AS VARCHAR(60) CHECK (VALUE LIKE '%@%')",
            (),
        )?;
        ddl.execute(
            "CREATE TABLE showcase ( \
              flag  BOOLEAN, \
              big   INT128, \
              money DECFLOAT(34), \
              born  TIMESTAMP WITH TIME ZONE, \
              mail  d_email)",
            (),
        )?;
        ddl.commit()?;
    }

    let mut tra = SimpleTransaction::new(&mut conn, cfg)?;
    tra.execute(
        "INSERT INTO showcase VALUES ( \
          TRUE, \
          170141183460469231731687303715884105727, \
          0.1, \
          TIMESTAMP '2026-07-21 12:00:00 Europe/Bucharest', \
          'user@example.com')",
        (),
    )?;

    // -- 2. The domain's CHECK travels with the type, and the violation
    //       comes back as a *typed* error: FbError::Sql { code, msg }.
    match tra.execute("INSERT INTO showcase (mail) VALUES ('not-an-address')", ()) {
        Ok(_) => println!("\nBUG: domain CHECK did not fire"),
        Err(FbError::Sql { code, msg, .. }) => println!(
            "\ndomain CHECK rejected 'not-an-address' (FbError::Sql, sqlcode {}):\n    {}",
            code,
            msg.lines().next().unwrap_or("")
        ),
        Err(e) => println!("\nunexpected error kind: {}", e),
    }

    // -- 3. The FB4 types: the whole row fetches, and column by column
    //       INT128 lands in its own variant while DECFLOAT(34) and
    //       TIMESTAMP WITH TIME ZONE come back as Text (the driver has the
    //       value sent as VARCHAR instead of SQL_DEC34 / SQL_TIMESTAMP_TZ).
    println!("\nSELECT * FROM showcase:");
    match tra.query::<(), Row>("SELECT * FROM showcase", ()) {
        Ok(rows) => println!("    fetched {} row, {} columns", rows.len(), rows[0].cols.len()),
        Err(e) => println!("    FAILED: {}", e),
    }

    println!("\ncolumn by column:");
    for col in ["flag", "mail", "big", "money", "born"] {
        match tra.query_first::<(), Row>(&format!("SELECT {} FROM showcase", col), ()) {
            Ok(Some(row)) => println!("  {:<5} -> {}", col, variant(&row.cols[0].value)),
            Ok(None) => println!("  {:<5} -> no row", col),
            Err(e) => println!("  {:<5} -> FETCH FAILED: {}", col, e),
        }
    }

    // -- 4. The explicit route: CAST to VARCHAR on the server — the
    //       engine's own conversion, and the same text as above.
    println!("\nserver-side CAST(... AS VARCHAR) — the same rendering, explicitly:");
    let row: Option<Row> = tra.query_first(
        "SELECT CAST(big AS VARCHAR(45)) AS big, \
         CAST(money AS VARCHAR(45)) AS money, \
         CAST(born AS VARCHAR(60)) AS born \
         FROM showcase",
        (),
    )?;
    for col in &row.unwrap().cols {
        println!("  {:<5} -> {}", col.name.to_lowercase(), col_text(col));
    }

    tra.commit()?;
    println!("\ndone.");
    Ok(())
}
