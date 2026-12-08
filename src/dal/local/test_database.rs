use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::str::FromStr;

#[derive(Debug, PartialEq, Eq)]
struct DatabaseTarget {
    url_key: &'static str,
    database: String,
    role: String,
}

fn test_target(
    database_override: Option<String>,
    role_override: Option<String>,
) -> Result<DatabaseTarget, &'static str> {
    match (database_override, role_override) {
        (None, None) => Ok(DatabaseTarget {
            url_key: "HIPPOCAMPUS_TEST_DATABASE_URL",
            database: "hippocampus_v2_test".into(),
            role: "appuser".into(),
        }),
        (Some(database), Some(role)) => {
            let db_prefix = "hippocampus_smoke_";
            let role_prefix = "hippocampus_smoke_";
            let db_token = database
                .strip_prefix(db_prefix)
                .ok_or("test database is not in the smoke namespace")?;
            let role_token = role
                .strip_prefix(role_prefix)
                .ok_or("test role is not in the smoke namespace")?;
            if db_token.len() < 8
                || db_token.len() > 32
                || !db_token
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                || db_token != role_token
            {
                return Err("test database and role must share one lowercase hex smoke token");
            }
            Ok(DatabaseTarget {
                url_key: "HIPPOCAMPUS_TEST_DATABASE_URL",
                database,
                role,
            })
        }
        _ => Err("test database and role overrides must be supplied together"),
    }
}

fn selected_target(
    production: bool,
    database_override: Option<String>,
    role_override: Option<String>,
) -> Result<DatabaseTarget, &'static str> {
    if production {
        // Test overrides are intentionally ignored in production mode.
        Ok(DatabaseTarget {
            url_key: "HIPPOCAMPUS_DATABASE_URL",
            database: "hippocampus".into(),
            role: "appuser".into(),
        })
    } else {
        test_target(database_override, role_override)
    }
}

fn optional_test_target_env(key: &str) -> Result<Option<String>, &'static str> {
    match std::env::var(key) {
        Ok(value) => Ok(Some(value)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => Err("test target identity is invalid"),
    }
}

/// Development and all tests stay on the isolated copy.
pub async fn connect() -> Result<PgPool, Box<dyn std::error::Error>> {
    connect_target(false).await
}
/// Only an explicit production launch selects the production database.
pub async fn connect_target(production: bool) -> Result<PgPool, Box<dyn std::error::Error>> {
    let target = if production {
        selected_target(true, None, None)
    } else {
        selected_target(
            false,
            optional_test_target_env("HIPPOCAMPUS_TEST_DATABASE_NAME")?,
            optional_test_target_env("HIPPOCAMPUS_TEST_DATABASE_ROLE")?,
        )
    }
    .map_err(|_| "Database name or role is not approved")?;
    let url = std::env::var(target.url_key).map_err(|_| "Database secret is missing")?;
    let url = url.replacen("postgresql+psycopg://", "postgresql://", 1);
    let options = PgConnectOptions::from_str(&url).map_err(|_| "Database address is invalid")?;
    if options.get_database() != Some(target.database.as_str())
        || options.get_username() != target.role.as_str()
    {
        return Err("Database name or role is not approved".into());
    }
    PgPoolOptions::new()
        .max_connections(crate::core::config::Config::default().database_connections)
        .connect_with(options)
        .await
        .map_err(|_| "Database connection failed".into())
}

#[cfg(test)]
mod isolated_target_tests {
    use super::{DatabaseTarget, selected_target, test_target};

    #[test]
    fn default_test_target_remains_unchanged() {
        assert_eq!(
            test_target(None, None).unwrap(),
            DatabaseTarget {
                url_key: "HIPPOCAMPUS_TEST_DATABASE_URL",
                database: "hippocampus_v2_test".into(),
                role: "appuser".into(),
            }
        );
    }

    #[test]
    fn production_target_is_fixed_even_when_test_overrides_are_present() {
        assert_eq!(
            selected_target(
                true,
                Some("hippocampus_smoke_deadbeef".into()),
                Some("hippocampus_smoke_deadbeef".into())
            )
            .unwrap(),
            DatabaseTarget {
                url_key: "HIPPOCAMPUS_DATABASE_URL",
                database: "hippocampus".into(),
                role: "appuser".into(),
            }
        );
    }

    #[test]
    fn paired_dedicated_smoke_target_is_accepted() {
        assert_eq!(
            test_target(
                Some("hippocampus_smoke_0123456789abcdef".into()),
                Some("hippocampus_smoke_0123456789abcdef".into())
            )
            .unwrap()
            .database,
            "hippocampus_smoke_0123456789abcdef"
        );
    }

    #[test]
    fn partial_override_is_rejected() {
        assert!(test_target(Some("hippocampus_smoke_01234567".into()), None).is_err());
        assert!(test_target(None, Some("hippocampus_smoke_01234567".into())).is_err());
    }

    #[test]
    fn mismatched_or_unsafe_tokens_are_rejected() {
        assert!(
            test_target(
                Some("hippocampus_smoke_01234567".into()),
                Some("hippocampus_smoke_89abcdef".into())
            )
            .is_err()
        );
        for token in [
            "short",
            "UPPERCASE",
            "../escape123",
            "012345678901234567890123456789012",
        ] {
            let name = format!("hippocampus_smoke_{token}");
            assert!(test_target(Some(name.clone()), Some(name)).is_err());
        }
    }
}
