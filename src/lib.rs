#![forbid(unsafe_code)]

pub mod audit;
pub mod crypto;
pub mod handlers;
pub mod iam;
pub mod keys;
pub mod ledger;
pub mod quantum_simulator;
pub mod receipts;
pub mod scim;
pub mod telemetry;

pub async fn init_db(pool: &sqlx::PgPool) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(include_str!("../db/init.sql"))
        .execute(pool)
        .await?;
    Ok(())
}
