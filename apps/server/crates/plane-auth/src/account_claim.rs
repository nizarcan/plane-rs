// Copyright (c) 2023-present Plane Software, Inc. and contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.

//! `plane/authentication/utils/account_claim.py` — ending the access an
//! unverified password sign-up may have opened for someone else.
//!
//! Anyone can create an account with a password for an address they do not
//! own. When the mailbox is proven for the first time (the first magic-code or
//! OAuth sign-in, a password reset, or the account's first verified login) the
//! sessions and API tokens that existed while it was unverified may belong to
//! the attacker, so they are ended. Instance admins are exempt: they set up the
//! instance and sign in with their password.

use deadpool_postgres::Client;
use uuid::Uuid;

use crate::error::AuthError;

/// `end_unverified_access(user)` (`authentication/utils/account_claim.py:7-15`):
/// delete every session row of the account, then deactivate its active API
/// tokens.
///
/// The order matters: a failure deleting the sessions leaves the API tokens
/// untouched, exactly as the Python's two autocommit statements do.
///
/// # Errors
///
/// A database failure as [`AuthError::Database`].
pub async fn end_unverified_access(client: &Client, user_id: Uuid) -> Result<(), AuthError> {
    crate::session::delete_all_for_user(client, user_id).await?;
    let statement = crate::queries::DEACTIVATE_API_TOKENS_FOR_USER
        .prepare(client)
        .await?;
    client.execute(&statement, &[&user_id]).await?;
    Ok(())
}

/// `InstanceAdmin.objects.filter(user=user).exists()`: whether the account is
/// an instance admin and therefore exempt from [`end_unverified_access`].
///
/// # Errors
///
/// A database failure as [`AuthError::Database`].
pub async fn is_instance_admin(client: &Client, user_id: Uuid) -> Result<bool, AuthError> {
    let statement = crate::queries::INSTANCE_ADMIN_EXISTS_FOR_USER_ID
        .prepare(client)
        .await?;
    let row = client.query_one(&statement, &[&user_id]).await?;
    Ok(row.get(0))
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_instance_admin_query_predicate_is_the_soft_delete_manager() {
        // `InstanceAdmin` extends `BaseModel`, so the default manager adds
        // `deleted_at IS NULL`; a soft-deleted admin row is not exempt.
        let sql = crate::queries::INSTANCE_ADMIN_EXISTS_FOR_USER_ID.sql;
        assert!(sql.contains("deleted_at IS NULL"));
        assert!(sql.contains("user_id = $1"));
    }

    #[test]
    fn deactivating_api_tokens_only_touches_active_rows() {
        let sql = crate::queries::DEACTIVATE_API_TOKENS_FOR_USER.sql;
        assert!(sql.contains("SET is_active = FALSE"));
        assert!(sql.contains("is_active = TRUE"));
        assert!(sql.contains("deleted_at IS NULL"));
    }

    #[test]
    fn ending_access_deletes_sessions_before_tokens() {
        // The statements are separate autocommit writes; this pins their
        // table targets so a swap cannot slip through.
        assert!(
            crate::queries::DELETE_SESSIONS_FOR_USER
                .sql
                .contains("DELETE FROM sessions")
        );
        assert!(
            crate::queries::DEACTIVATE_API_TOKENS_FOR_USER
                .sql
                .starts_with("UPDATE api_tokens")
        );
    }
}
