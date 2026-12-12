//! migration.rs — the migration-and-interoperability scenario in Rust.
//!
//! The rsfbclient twin of ../cpp/migration.cpp.  The C++ sample reads the
//! DESCRIBED wire type codes off IMessageMetadata; here each fetched
//! Column carries its described code (raw_type) next to the value, which
//! rsfbclient has already mapped onto its small SqlType enum (Text /
//! Integer / Int128 / Floating / Decimal / Timestamp / Boolean / Binary /
//! Octets / ...).  That mapping IS the migration story: this sample
//! probes the same TYPE_PROBE table column by column and prints what
//! each Firebird type actually arrives as — INT128 and NUMERIC(38,8)
//! exactly (i128, FixedDecimal), CHAR OCTETS as raw bytes, and the two
//! types with no Rust-side variant (DECFLOAT, TIMESTAMP WITH TIME ZONE)
//! as Text, the same rendering as the server-side CAST to VARCHAR every
//! generic "select and copy strings" ETL ends up using.
//! See ../../migration-and-interoperability.md.
//!
//! Run (see ../README.md):  cargo run --bin migration

use fb_handson_rust::connect;
use rsfbclient::{prelude::*, FbError, Row, SimpleTransaction, SqlType};

fn type_name(t: u32) -> &'static str {
    match t {
        452 => "SQL_TEXT (CHAR)",
        448 => "SQL_VARYING (VARCHAR)",
        500 => "SQL_SHORT",
        496 => "SQL_LONG",
        580 => "SQL_INT64",
        32752 => "SQL_INT128",
        480 => "SQL_DOUBLE",
        32760 => "SQL_DEC16 (DECFLOAT 16)",
        32762 => "SQL_DEC34 (DECFLOAT 34)",
        510 => "SQL_TIMESTAMP",
        32754 => "SQL_TIMESTAMP_TZ",
        32764 => "SQL_BOOLEAN",
        520 => "SQL_BLOB",
        _ => "?",
    }
}

fn materialized(col: &rsfbclient::Column) -> String {
    let value = match &col.value {
        SqlType::Text(s) => format!("Text      {:?}", s),
        SqlType::TextBlob(s) => format!("TextBlob  {:?}", s),
        SqlType::Integer(i) => format!("Integer   {}", i),
        SqlType::Int128(i) => format!("Int128    {}", i),
        SqlType::Floating(f) => format!("Floating  {}", f),
        SqlType::Decimal(d) => format!("Decimal   {}", d),
        SqlType::Timestamp(t) => format!("Timestamp {}", t),
        SqlType::Boolean(b) => format!("Boolean   {}", b),
        SqlType::Binary(b) => format!("Binary    {} bytes", b.len()),
        SqlType::Octets(b) => format!(
            "Octets    {}",
            b.iter().map(|x| format!("{:02X}", x)).collect::<String>()
        ),
        SqlType::Array(id) => format!("Array     {:#x}", id.as_u64()),
        SqlType::Null => "Null".to_string(),
    };
    format!("{:<28} (wire type {} {})", value, col.raw_type, type_name(col.raw_type))
}

fn main() -> Result<(), FbError> {
    let mut conn = connect("migration")?;
    let mut tra = SimpleTransaction::new(&mut conn, Default::default())?;

    let _ = tra.execute("DROP TABLE TYPE_PROBE", ());
    tra.execute(
        "CREATE TABLE TYPE_PROBE (\
           C_INT128 INT128,\
           C_NUM    NUMERIC(38,8),\
           C_DEC    DECFLOAT(34),\
           C_TSTZ   TIMESTAMP WITH TIME ZONE,\
           C_BOOL   BOOLEAN,\
           C_UUID   CHAR(16) CHARACTER SET OCTETS,\
           C_VC     VARCHAR(20))",
        (),
    )?;
    tra.commit_retaining()?;
    // Fixed UUID (the C++ twin uses GEN_UUID()): deterministic bytes make
    // the driver's behaviour below reproducible.
    tra.execute(
        "INSERT INTO TYPE_PROBE VALUES (\
           170141183460469231731687303715884105727,\
           123456789012345678901234567890.12345678,\
           1.234567890123456789012345678901234E+10,\
           TIMESTAMP '2026-07-21 12:00:00 Europe/Bucharest',\
           TRUE, CHAR_TO_UUID('E9E9E9E9-E9E9-E9E9-A9E9-E9E9E9E9E9E9'),\
           'naïve ütf8 text')",
        (),
    )?;
    tra.commit_retaining()?;

    // -- 1. what rsfbclient materializes, column by column --------------
    println!("what rsfbclient materializes, column by column:\n");
    for col in ["C_INT128", "C_NUM", "C_DEC", "C_TSTZ", "C_BOOL", "C_UUID", "C_VC"] {
        let fetched: Result<Option<Row>, FbError> =
            tra.query_first(&format!("SELECT {} FROM TYPE_PROBE", col), ());
        match fetched {
            Ok(Some(row)) => println!("  {:<8} -> {}", col, materialized(&row.cols[0])),
            Ok(None) => println!("  {:<8} -> (no rows)", col),
            Err(e) => println!(
                "  {:<8} -> ERROR: {}",
                col,
                e.to_string().lines().next().unwrap_or("")
            ),
        }
    }
    println!(
        "\n  (INT128 and NUMERIC(38,8) arrive exactly, as i128 and FixedDecimal;\n\
         \x20  DECFLOAT and TIMESTAMP WITH TIME ZONE have no SqlType variant, so\n\
         \x20  rsfbclient has them sent as VARCHAR and they arrive as Text.\n\
         \x20  CHAR OCTETS arrives as Octets — raw bytes, no charset decode.)"
    );

    // A scaled NUMERIC that fits 64 bits keeps its scale the same way:
    let row: Option<Row> =
        tra.query_first("SELECT CAST(12345.6789 AS NUMERIC(18,4)) FROM RDB$DATABASE", ())?;
    println!(
        "\n  NUMERIC(18,4) 12345.6789 -> {}\n\
         \x20  (declared SQL_INT64 scale -4; delivered as coefficient + scale,\n\
         \x20  exact — f64 is an explicit conversion, see numerics.rs)",
        materialized(&row.unwrap().cols[0])
    );

    // -- 2. the text face: engine-rendered strings, one per column ------
    println!("\nsame row with every column CAST to VARCHAR on the server:\n");
    let (i128s, nums, decs, tstzs, bools, vcs, uuids): (String, String, String, String, String, String, String) = tra
        .query_first(
            "SELECT CAST(C_INT128 AS VARCHAR(50)), CAST(C_NUM AS VARCHAR(50)), \
                    CAST(C_DEC AS VARCHAR(50)), CAST(C_TSTZ AS VARCHAR(60)), \
                    CAST(C_BOOL AS VARCHAR(10)), CAST(C_VC AS VARCHAR(20)), \
                    CAST(UUID_TO_CHAR(C_UUID) AS VARCHAR(40)) \
             FROM TYPE_PROBE",
            (),
        )?
        .unwrap();
    println!("  {:<8} = {}", "C_INT128", i128s);
    println!("  {:<8} = {}", "C_NUM", nums);
    println!("  {:<8} = {}", "C_DEC", decs);
    println!("  {:<8} = {}", "C_TSTZ", tstzs);
    println!("  {:<8} = {}", "C_BOOL", bools);
    println!("  {:<8} = {}", "C_VC", vcs);
    println!("  {:<8} = {}   (rendered via UUID_TO_CHAR)", "C_UUID", uuids);

    tra.commit()?;
    println!("\ndone.");
    Ok(())
}
