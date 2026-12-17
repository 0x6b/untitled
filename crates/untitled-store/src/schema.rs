use toasty::{
    Db, Error, Result,
    schema::Load,
    sql::{query, statement},
    stmt::Value,
};

#[cfg(test)]
mod tests;

pub(super) fn scalar<T: Load<Output = T>>(rows: Vec<Value>) -> Result<T> {
    let row = rows
        .into_iter()
        .next()
        .ok_or_else(|| Error::invalid_statement("Missing result"))?;
    T::load(row.into_record()[0].take())
}

// Each database owns its list. Step 1 checks the unversioned layout without reading any rows.
// New databases start with the latest schema, so never replay ALTERs on them.
pub(super) async fn migrate(
    db: &mut Db,
    name: &str,
    create: &[&str],
    steps: &[&[&str]],
) -> Result<()> {
    let mut tx = db.transaction().await?;
    let version: i64 = scalar(query("PRAGMA user_version").exec(&mut tx).await?)?;
    let Some(pending) = steps.get(version as usize..) else {
        return Err(Error::invalid_schema(format!(
            "Unsupported {name} database version {version} (expected {})",
            steps.len()
        )));
    };
    if !pending.is_empty() {
        if version == 0
            && !create.is_empty()
            && query("SELECT 1 FROM sqlite_schema LIMIT 1")
                .exec(&mut tx)
                .await?
                .is_empty()
        {
            for &sql in create {
                statement(sql).exec(&mut tx).await?;
            }
        } else {
            for step in pending {
                for &sql in *step {
                    query(sql).exec(&mut tx).await?;
                }
            }
        }
        statement(format!("PRAGMA user_version = {}", steps.len()))
            .exec(&mut tx)
            .await?;
    }
    tx.commit().await
}

pub(super) async fn migrate_wal(
    db: &mut Db,
    name: &str,
    create: &[&str],
    steps: &[&[&str]],
) -> Result<()> {
    migrate(db, name, create, steps).await?;
    // Changing journal mode writes to the file, so check compatibility first.
    query("PRAGMA journal_mode=WAL").exec(db).await?;
    Ok(())
}
