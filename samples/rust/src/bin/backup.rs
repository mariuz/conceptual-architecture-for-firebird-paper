//! backup.rs — companion to ../../backup-and-recovery.md
//!
//! The rsfbclient twin of ../cpp/backup.cpp.  The C++ sample drives a gbak
//! backup + restore round trip through the Services API (isc_action_svc_backup
//! / _restore, streaming the verbose log line by line), and node-firebird's
//! pure-JS twin does the same over op_service_attach.  rsfbclient's
//! `services` module does it too, on the NATIVE backend only:
//! ServiceManager attaches to service_mgr through libfbclient and offers
//! exactly these two actions (plus the server version) — no trace,
//! nbackup, validation or user actions, and nothing on the pure_rust
//! backend, whose wire implementation has no service opcodes.
//!
//! So this twin prepares the source database in-driver, runs
//! backup_with_output / restore_with_output — the verbose gbak log arrives
//! through a closure, one line per call — and verifies the restored copy
//! in-driver again.  The backup runs while the source attachment is still
//! open: gbak reads through a snapshot transaction (the "online" property
//! of the document's gbak section).
//!
//! Run (see ../README.md):  cargo run --bin backup

use fb_handson_rust::{connect, db_path, password, user};
use rsfbclient::services::{ServiceManager, SvcBackupOptions, SvcRestoreOptions};
use rsfbclient::{prelude::*, FbError, SimpleTransaction};

const FBK: &str = "/tmp/fbhandson/backup_rust.fbk"; // server-side path
const DB_RESTORED: &str = "/tmp/fbhandson/backup_rust_restored.fdb";

fn main() -> Result<(), FbError> {
    let db_src = db_path("backup");

    // -- 1. scratch source database (idempotent) ----------------------------
    let mut conn = connect("backup")?;
    {
        let mut tr = SimpleTransaction::new(&mut conn, TransactionConfiguration::default())?;
        let _ = tr.execute("DROP TABLE BR_ITEMS", ());
        tr.execute(
            "CREATE TABLE BR_ITEMS (ID INT NOT NULL PRIMARY KEY, NAME VARCHAR(30))",
            (),
        )?;
        tr.commit()?;
    }
    {
        let mut tr = SimpleTransaction::new(&mut conn, TransactionConfiguration::default())?;
        tr.execute("INSERT INTO BR_ITEMS VALUES (1, 'alpha')", ())?;
        tr.execute("INSERT INTO BR_ITEMS VALUES (2, 'beta')", ())?;
        tr.execute("INSERT INTO BR_ITEMS VALUES (3, 'gamma')", ())?;
        tr.commit()?;
    }
    println!("source ready: BR_ITEMS with 3 rows");

    // -- 2. attach to the service manager (native backend only) -------------
    let mut svc = ServiceManager::builder()
        .host("localhost")
        .user(user())
        .pass(password())
        .attach()?;
    println!("\nservice manager attached: {}", svc.server_version()?);

    // -- 3. backup while the source attachment is still open ----------------
    // Both paths are SERVER paths; the closure receives the verbose log,
    // prefixed here like the C++ sample's isc_info_svc_line loop.
    println!("\n== backup: {} -> {} ==", db_src, FBK);
    svc.backup_with_output(&db_src, FBK, SvcBackupOptions::default(), |line| {
        println!("  gbak> {}", line)
    })?;

    // -- 4. restore (replace) -----------------------------------------------
    println!("\n== restore: {} -> {} ==", FBK, DB_RESTORED);
    let opts = SvcRestoreOptions {
        replace: true,
        ..SvcRestoreOptions::default()
    };
    svc.restore_with_output(FBK, DB_RESTORED, opts, |line| println!("  gbak> {}", line))?;
    svc.detach()?;

    // -- 5. prove the restored copy has the data, back in-driver ------------
    let mut restored = rsfbclient::builder_native()
        .with_dyn_link()
        .with_remote()
        .host("localhost")
        .db_name(DB_RESTORED)
        .user(user())
        .pass(password())
        .connect()?;
    let (n, mx): (i64, String) = restored
        .query_first("SELECT COUNT(*), MAX(NAME) FROM BR_ITEMS", ())?
        .unwrap();
    println!("\nrestored database says: {} rows, max name = {}", n, mx);
    println!("done.");
    Ok(())
}
