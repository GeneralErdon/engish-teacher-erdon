//! The schema's migrations, in order. `PRAGMA user_version` records how far a file has come.

use rusqlite_migration::{M, Migrations};

/// Every migration, the first one creating the schema of the Python api's revision 0005.
#[must_use]
pub fn migrations() -> Migrations<'static> {
    Migrations::new(vec![M::up(include_str!(
        "../../../migrations/0001_initial.sql"
    ))])
}
