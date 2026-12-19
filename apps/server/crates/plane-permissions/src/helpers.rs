// Copyright (c) 2023-present Plane Software, Inc. and contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.

//! `issue_hidden_from_guest` (`plane/app/permissions/base.py:106-141`).
//!
//! Not a permission class: the issue sub-resource views call it from
//! `initial()`/the handler and translate `true` into their own 403 — the issue
//! views raise `PermissionDenied("You are not allowed to view this issue")`
//! (a `{"detail": …}` body), the attachment and comment views return
//! `{"error": "You are not allowed to view this issue"}`. This crate returns
//! the boolean only; the caller owns the body, exactly as in Python.
//!
//! A restricted guest is an active project member with `role=GUEST` on a
//! project whose `guest_view_all_features` is false. Such a caller is hidden
//! from an issue they did not create; ownership uses `Issue.objects` (the
//! soft-deletion manager), so the guest's own archived, draft and triage
//! issues stay visible.

use uuid::Uuid;

use crate::queries as catalog;
use crate::{Error, PermCtx, parse_uuid};

/// Return `true` when the caller must not see the issue or its sub-resources.
pub async fn issue_hidden_from_guest(
    ctx: &PermCtx<'_>,
    slug: &str,
    project_id: &str,
    issue_id: &str,
) -> Result<bool, Error> {
    // `member=request.user` in the first filter: an anonymous caller raises the
    // same ValidationError here as inside a permission class.
    let user = ctx.user_id()?;
    let project_id = parse_uuid("project_id", project_id)?;
    issue_hidden_from_guest_user_on(ctx.client, user, project_id, issue_id, Some(slug)).await
}

/// `issue_hidden_from_guest_user` (`plane/app/permissions/base.py:126-150`):
/// the same rule for a user id, for background tasks or handlers without a
/// request; `slug` optionally scopes both lookups to that workspace.
pub async fn issue_hidden_from_guest_user(
    client: &deadpool_postgres::Client,
    user: Uuid,
    project_id: Uuid,
    issue_id: Uuid,
    slug: Option<&str>,
) -> Result<bool, Error> {
    issue_hidden_from_guest_user_on(client, user, project_id, &issue_id.to_string(), slug).await
}

async fn issue_hidden_from_guest_user_on(
    client: &deadpool_postgres::Client,
    user: Uuid,
    project_id: Uuid,
    issue_id: &str,
    slug: Option<&str>,
) -> Result<bool, Error> {
    let is_restricted_guest: bool = match slug {
        Some(slug) => {
            let statement = catalog::RESTRICTED_GUEST_EXISTS.prepare(client).await?;
            client
                .query_one(&statement, &[&user, &project_id, &slug])
                .await?
                .get(0)
        }
        None => {
            let statement = catalog::RESTRICTED_GUEST_EXISTS_BY_PROJECT
                .prepare(client)
                .await?;
            client
                .query_one(&statement, &[&user, &project_id])
                .await?
                .get(0)
        }
    };
    if !is_restricted_guest {
        return Ok(false);
    }

    let issue_id = parse_uuid("issue_id", issue_id)?;
    let owns_issue: bool = match slug {
        Some(slug) => {
            let statement = catalog::ISSUE_OWNED_BY_USER.prepare(client).await?;
            client
                .query_one(&statement, &[&issue_id, &project_id, &user, &slug])
                .await?
                .get(0)
        }
        None => {
            let statement = catalog::ISSUE_OWNED_BY_USER_BY_PROJECT
                .prepare(client)
                .await?;
            client
                .query_one(&statement, &[&issue_id, &project_id, &user])
                .await?
                .get(0)
        }
    };
    Ok(!owns_issue)
}

/// SQL predicate for `Issue.objects.filter(visible_issue_q(user))` against
/// the issue row aliased `issue_alias`. `user_sql` is a placeholder expression
/// supported by the caller's query (for example `$3` or `$2`). Reproduces the
/// three branches of `visible_issue_q` (`plane/app/permissions/base.py:150-174`).
#[must_use]
pub fn visible_issue_sql(issue_alias: &str, user_sql: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM issues vi WHERE vi.id = {issue_alias}.id AND vi.deleted_at IS NULL \
         AND (EXISTS (SELECT 1 FROM project_members pm WHERE pm.project_id = vi.project_id \
                       AND pm.member_id = {user_sql} AND pm.is_active AND pm.deleted_at IS NULL \
                       AND pm.role > 5) \
           OR EXISTS (SELECT 1 FROM project_members pm JOIN projects vp ON vp.id = pm.project_id \
                      WHERE pm.project_id = vi.project_id AND pm.member_id = {user_sql} \
                        AND pm.is_active AND pm.deleted_at IS NULL AND pm.role = 5 \
                        AND vp.guest_view_all_features) \
           OR EXISTS (SELECT 1 FROM project_members pm JOIN projects vp ON vp.id = pm.project_id \
                      WHERE pm.project_id = vi.project_id AND pm.member_id = {user_sql} \
                        AND pm.is_active AND pm.deleted_at IS NULL AND pm.role = 5 \
                        AND NOT vp.guest_view_all_features AND vi.created_by_id = {user_sql})))"
    )
}
