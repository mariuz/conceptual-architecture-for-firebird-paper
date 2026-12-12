//! numerics.rs — the numeric-and-precision-arithmetic scenario in Rust.
//!
//! The rsfbclient twin of ../cpp/numerics.cpp.  rsfbclient delivers a
//! scaled NUMERIC as SqlType::Decimal(FixedDecimal) — the wire's scaled
//! integer kept as coefficient + scale — so the exactness the type exists
//! for survives the trip; asking for f64 instead is an explicit, lossy
//! conversion, and the sample shows the cent it costs past 2^53.  INT128
//! arrives as a native i128.  DECFLOAT has no Rust-side type: the driver
//! asks for it as VARCHAR (it rewrites the XSQLVAR to SQL_VARYING), so the
//! value arrives as exact decimal *text* — fetchable as String, refused as
//! f64.  That split is the teaching delta here.
//! See ../../numeric-and-precision-arithmetic.md.
//!
//! Run (see ../README.md):  cargo run --bin numerics

use fb_handson_rust::connect;
use rsfbclient::{prelude::*, FbError, FixedDecimal, Row, SimpleTransaction};

fn first_line(e: &FbError) -> String {
    e.to_string().lines().next().unwrap_or("").to_string()
}

fn main() -> Result<(), FbError> {
    let mut conn = connect("numerics")?;
    let mut tra = SimpleTransaction::new(&mut conn, Default::default())?;

    // -- 1. Exactness: the residue of (0.1 + 0.2) - 0.3.
    let (dbl,): (f64,) = tra
        .query_first(
            "SELECT (CAST(0.1 AS DOUBLE PRECISION) + 0.2) - 0.3 FROM RDB$DATABASE",
            (),
        )?
        .unwrap();
    println!("(0.1+0.2)-0.3 in DOUBLE PRECISION : {:e}", dbl);
    let (dec,): (String,) = tra
        .query_first(
            "SELECT CAST((CAST(0.1 AS DECFLOAT(34)) + 0.2) - 0.3 AS VARCHAR(45)) FROM RDB$DATABASE",
            (),
        )?
        .unwrap();
    println!("(0.1+0.2)-0.3 in DECFLOAT(34)     : {}   (via server-side CAST)", dec);
    // A raw DECFLOAT column arrives as text: String works, f64 is refused.
    let (raw,): (String,) = tra
        .query_first("SELECT CAST(1.5 AS DECFLOAT(34)) FROM RDB$DATABASE", ())?
        .unwrap();
    println!("raw DECFLOAT fetch as String      : {}   (the driver has it sent as VARCHAR)", raw);
    match tra.query_first::<(), (f64,)>("SELECT CAST(1.5 AS DECFLOAT(34)) FROM RDB$DATABASE", ()) {
        Ok(_) => println!("BUG: raw DECFLOAT fetch as f64 unexpectedly worked"),
        Err(e) => println!("raw DECFLOAT fetch as f64         : ERROR: {}\n", first_line(&e)),
    }

    // -- 2. NUMERIC on the wire: a scaled SQL_INT64 — which rsfbclient
    //       hands over as the same scaled integer, a FixedDecimal.
    let row: Option<Row> = tra.query_first(
        "SELECT CAST(12345.6789 AS NUMERIC(18,4)) FROM RDB$DATABASE",
        (),
    )?;
    let col = &row.unwrap().cols[0];
    let val = match col.value {
        rsfbclient::SqlType::Decimal(d) => d,
        _ => unreachable!("NUMERIC arrives as Decimal"),
    };
    println!(
        "NUMERIC(18,4) 12345.6789: wire type {} (SQL_INT64, scaled integer) —\n\
         \x20 delivered as FixedDecimal {{ coefficient: {}, scale: {} }} = {}",
        col.raw_type,
        val.coefficient(),
        val.scale(),
        val
    );

    // Where an f64 would bite: a scaled integer past 2^53.  FixedDecimal
    // keeps it; the explicit f64 conversion loses the cent.
    let (exact,): (FixedDecimal,) = tra
        .query_first(
            "SELECT CAST(90071992547409.93 AS NUMERIC(18,2)) FROM RDB$DATABASE",
            (),
        )?
        .unwrap();
    let (cents,): (f64,) = tra
        .query_first(
            "SELECT CAST(90071992547409.93 AS NUMERIC(18,2)) FROM RDB$DATABASE",
            (),
        )?
        .unwrap();
    let (cents_text,): (String,) = tra
        .query_first(
            "SELECT CAST(CAST(90071992547409.93 AS NUMERIC(18,2)) AS VARCHAR(25)) FROM RDB$DATABASE",
            (),
        )?
        .unwrap();
    println!(
        "NUMERIC(18,2) as FixedDecimal     : {}   <- exact (coefficient {})",
        exact,
        exact.coefficient()
    );
    println!(
        "NUMERIC(18,2) as f64              : {}   <- off by a cent (raw int 9007199254740993 > 2^53)",
        cents
    );
    println!(
        "NUMERIC(18,2) server text         : {}   <- the value the server actually stores\n",
        cents_text
    );

    // -- 3. INT128: the full range, and one step past it.
    let (max,): (i128,) = tra
        .query_first(
            "SELECT CAST(170141183460469231731687303715884105727 AS INT128) FROM RDB$DATABASE",
            (),
        )?
        .unwrap();
    println!("INT128 max  : {}   (fetched as i128; i128::MAX? {})", max, max == i128::MAX);
    match tra.query_first::<(), (String,)>(
        "SELECT CAST(CAST(170141183460469231731687303715884105727 AS INT128) + 1 AS VARCHAR(50)) \
         FROM RDB$DATABASE",
        (),
    ) {
        Ok(_) => println!("BUG: overflow not detected"),
        Err(e) => println!("INT128 max+1: {}\n", first_line(&e)),
    }

    // -- 4. DECFLOAT division by zero: trapped by default, Infinity once
    //       the session's traps are cleared.
    match tra.query_first::<(), (String,)>(
        "SELECT CAST(CAST(1 AS DECFLOAT(16)) / 0 AS VARCHAR(20)) FROM RDB$DATABASE",
        (),
    ) {
        Ok(_) => println!("BUG: default trap did not fire"),
        Err(e) => println!("1/0 with default traps : {}", first_line(&e)),
    }
    tra.execute("SET DECFLOAT TRAPS TO", ())?; // clear all traps (session-level)
    let (inf,): (String,) = tra
        .query_first(
            "SELECT CAST(CAST(1 AS DECFLOAT(16)) / 0 AS VARCHAR(20)) FROM RDB$DATABASE",
            (),
        )?
        .unwrap();
    println!("1/0 with traps cleared : {}", inf);

    tra.commit()?;
    println!("\ndone.");
    Ok(())
}
