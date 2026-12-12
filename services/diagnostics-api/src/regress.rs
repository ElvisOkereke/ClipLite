//! Regression detection: a report from a version at or above a group's `fixed_in`
//! means the fix did not hold.

/// Parses the numeric `major.minor.patch` of a version, ignoring any pre-release or
/// build suffix (`1.5.0-beta`, `1.5.0+abc`). Missing minor/patch count as 0.
fn parse(v: &str) -> Option<(u64, u64, u64)> {
    let core = v.trim().split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let mut next = |required: bool| -> Option<u64> {
        match parts.next() {
            Some(p) => p.parse().ok(),
            None if required => None,
            None => Some(0),
        }
    };
    let major = next(true)?;
    let minor = next(false)?;
    let patch = next(false)?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// True when `version >= fixed_in` (numeric semver-ish compare). False if either side
/// does not parse.
pub fn is_at_or_above(version: &str, fixed_in: &str) -> bool {
    match (parse(version), parse(fixed_in)) {
        (Some(v), Some(f)) => v >= f,
        _ => false,
    }
}

/// Reopens group `group_id` as `regressed` when it is `fixed` with a `fixed_in` that
/// `app_version` is at or above. Run inside the caller's transaction.
pub async fn reopen_if_regressed(conn: &mut sqlx::PgConnection, group_id: i64, app_version: &str) -> sqlx::Result<()> {
    // FOR UPDATE: a concurrent PATCH of fixed_in/status waits, so we never act on a stale value.
    let fixed_in: Option<String> = sqlx::query_scalar(
        "SELECT fixed_in FROM groups WHERE id = $1 AND status = 'fixed' AND fixed_in IS NOT NULL FOR UPDATE",
    )
    .bind(group_id)
    .fetch_optional(&mut *conn)
    .await?;
    if fixed_in.is_some_and(|f| is_at_or_above(app_version, &f)) {
        sqlx::query("UPDATE groups SET status = 'regressed', regressed_on = $2 WHERE id = $1")
            .bind(group_id)
            .bind(app_version)
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::is_at_or_above;

    #[test]
    fn equal_and_higher_versions_are_at_or_above() {
        assert!(is_at_or_above("1.5.0", "1.5.0"));
        assert!(is_at_or_above("1.10.0", "1.9.3"));
        assert!(is_at_or_above("2.0.0", "1.99.99"));
    }

    #[test]
    fn lower_version_is_not() {
        assert!(!is_at_or_above("1.4.9", "1.5.0"));
    }

    #[test]
    fn unparseable_is_false() {
        assert!(!is_at_or_above("garbage", "1.0.0"));
        assert!(!is_at_or_above("1.0.0", "garbage"));
        assert!(!is_at_or_above("1.2.3.4", "1.0.0"));
    }

    #[test]
    fn prerelease_suffix_is_ignored() {
        assert!(is_at_or_above("1.5.0-beta", "1.5.0"));
    }
}
