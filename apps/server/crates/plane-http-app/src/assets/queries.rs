// Copyright (c) 2023-present Plane Software, Inc. and contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.

//! The static SQL catalog of the `assets` group.
//!
//! Every statement reproduces a `QuerySet` from `plane/app/views/asset/` or
//! `plane/app/views/issue/attachment.py`:
//!
//! * the default manager's predicate `deleted_at IS NULL`
//!   (`plane/db/mixins.py:57`) is part of every statement except
//!   [`FILE_ASSET_EXISTS_IN_WORKSPACE`], which says it explicitly because the
//!   Python spells `deleted_at__isnull=True` on `all_objects`
//!   (`v2.py:834`);
//! * `Meta.ordering = ("-created_at",)` (`plane/db/models/asset.py:72`) is the
//!   `ORDER BY` of every multi-row statement, as the ORM emits it;
//! * a `filter(<relation>__field=…)` join does **not** apply the related
//!   model's soft-delete predicate — only the base model's manager does. The
//!   `INNER JOIN workspaces` below therefore filters on `slug` alone, exactly
//!   like the ORM (`packages/…` has no `w.deleted_at IS NULL`).
//!
//! `assets` has no dynamic SQL: every route filters on URL kwargs only, so
//! every statement here is prepared with `prepare_cached` (`DECISIONS.md` D1).

use plane_db::Query;
use plane_db::plane_query;

plane_query! {
    /// `FileAsset.objects.filter(asset=asset_key)`
    /// (`plane/app/views/asset/base.py:30`), then filtered in Python by
    /// `is_project_accessible_to` (`plane/db/models/asset.py:106`).
    ///
    /// Bind order: `$1` the asset key (`str(workspace_id) + "/" + asset_key`).
    FILE_ASSETS_BY_ASSET = "assets_file_assets_by_asset",
    "SELECT fa.\"created_at\", fa.\"updated_at\", fa.\"created_by_id\", \
     fa.\"updated_by_id\", fa.\"deleted_at\", fa.\"id\", fa.\"attributes\", \
     fa.\"asset\", fa.\"user_id\", fa.\"workspace_id\", fa.\"draft_issue_id\", \
     fa.\"project_id\", fa.\"issue_id\", fa.\"comment_id\", fa.\"page_id\", \
     fa.\"entity_type\", fa.\"entity_identifier\", fa.\"is_deleted\", \
     fa.\"is_archived\", fa.\"external_id\", fa.\"external_source\", fa.\"size\", \
     fa.\"is_uploaded\", fa.\"storage_metadata\" \
     FROM file_assets fa \
     WHERE fa.\"deleted_at\" IS NULL AND fa.\"asset\" = $1 \
     ORDER BY fa.\"created_at\" DESC",
    [
        ("created_at", Timestamptz),
        ("updated_at", Timestamptz),
        ("created_by_id", Uuid),
        ("updated_by_id", Uuid),
        ("deleted_at", Timestamptz),
        ("id", Uuid),
        ("attributes", Jsonb),
        ("asset", Varchar),
        ("user_id", Uuid),
        ("workspace_id", Uuid),
        ("draft_issue_id", Uuid),
        ("project_id", Uuid),
        ("issue_id", Uuid),
        ("comment_id", Uuid),
        ("page_id", Uuid),
        ("entity_type", Varchar),
        ("entity_identifier", Varchar),
        ("is_deleted", Bool),
        ("is_archived", Bool),
        ("external_id", Varchar),
        ("external_source", Varchar),
        ("size", Float8),
        ("is_uploaded", Bool),
        ("storage_metadata", Jsonb),
    ]
}

plane_query! {
    /// `FileAsset.objects.filter(asset=asset_key, created_by=request.user)`
    /// (`plane/app/views/asset/base.py:88`).
    ///
    /// Bind order: `$1` asset key, `$2` the caller's user id.
    USER_FILE_ASSETS_BY_ASSET = "assets_user_file_assets_by_asset",
    "SELECT fa.\"created_at\", fa.\"updated_at\", fa.\"created_by_id\", \
     fa.\"updated_by_id\", fa.\"deleted_at\", fa.\"id\", fa.\"attributes\", \
     fa.\"asset\", fa.\"user_id\", fa.\"workspace_id\", fa.\"draft_issue_id\", \
     fa.\"project_id\", fa.\"issue_id\", fa.\"comment_id\", fa.\"page_id\", \
     fa.\"entity_type\", fa.\"entity_identifier\", fa.\"is_deleted\", \
     fa.\"is_archived\", fa.\"external_id\", fa.\"external_source\", fa.\"size\", \
     fa.\"is_uploaded\", fa.\"storage_metadata\" \
     FROM file_assets fa \
     WHERE fa.\"deleted_at\" IS NULL AND fa.\"asset\" = $1 AND fa.\"created_by_id\" = $2 \
     ORDER BY fa.\"created_at\" DESC",
    [
        ("created_at", Timestamptz),
        ("updated_at", Timestamptz),
        ("created_by_id", Uuid),
        ("updated_by_id", Uuid),
        ("deleted_at", Timestamptz),
        ("id", Uuid),
        ("attributes", Jsonb),
        ("asset", Varchar),
        ("user_id", Uuid),
        ("workspace_id", Uuid),
        ("draft_issue_id", Uuid),
        ("project_id", Uuid),
        ("issue_id", Uuid),
        ("comment_id", Uuid),
        ("page_id", Uuid),
        ("entity_type", Varchar),
        ("entity_identifier", Varchar),
        ("is_deleted", Bool),
        ("is_archived", Bool),
        ("external_id", Varchar),
        ("external_source", Varchar),
        ("size", Float8),
        ("is_uploaded", Bool),
        ("storage_metadata", Jsonb),
    ]
}

plane_query! {
    /// `FileAsset.objects.get(id=asset_id)`
    /// (`plane/app/views/asset/v2.py:532`, the `AllowAny` static route, which
    /// has no workspace in its URL).
    ///
    /// Bind order: `$1` asset id.
    FILE_ASSET_BY_ID = "assets_file_asset_by_id",
    "SELECT fa.\"created_at\", fa.\"updated_at\", fa.\"created_by_id\", \
     fa.\"updated_by_id\", fa.\"deleted_at\", fa.\"id\", fa.\"attributes\", \
     fa.\"asset\", fa.\"user_id\", fa.\"workspace_id\", fa.\"draft_issue_id\", \
     fa.\"project_id\", fa.\"issue_id\", fa.\"comment_id\", fa.\"page_id\", \
     fa.\"entity_type\", fa.\"entity_identifier\", fa.\"is_deleted\", \
     fa.\"is_archived\", fa.\"external_id\", fa.\"external_source\", fa.\"size\", \
     fa.\"is_uploaded\", fa.\"storage_metadata\" \
     FROM file_assets fa \
     WHERE fa.\"deleted_at\" IS NULL AND fa.\"id\" = $1 \
     LIMIT 1",
    [
        ("created_at", Timestamptz),
        ("updated_at", Timestamptz),
        ("created_by_id", Uuid),
        ("updated_by_id", Uuid),
        ("deleted_at", Timestamptz),
        ("id", Uuid),
        ("attributes", Jsonb),
        ("asset", Varchar),
        ("user_id", Uuid),
        ("workspace_id", Uuid),
        ("draft_issue_id", Uuid),
        ("project_id", Uuid),
        ("issue_id", Uuid),
        ("comment_id", Uuid),
        ("page_id", Uuid),
        ("entity_type", Varchar),
        ("entity_identifier", Varchar),
        ("is_deleted", Bool),
        ("is_archived", Bool),
        ("external_id", Varchar),
        ("external_source", Varchar),
        ("size", Float8),
        ("is_uploaded", Bool),
        ("storage_metadata", Jsonb),
    ]
}

plane_query! {
    /// `FileAsset.objects.get(id=asset_id, workspace__slug=slug)`
    /// (`plane/app/views/asset/v2.py:498`).
    ///
    /// Bind order: `$1` asset id, `$2` workspace slug.
    FILE_ASSET_BY_ID_IN_WORKSPACE = "assets_file_asset_by_id_in_workspace",
    "SELECT fa.\"created_at\", fa.\"updated_at\", fa.\"created_by_id\", \
     fa.\"updated_by_id\", fa.\"deleted_at\", fa.\"id\", fa.\"attributes\", \
     fa.\"asset\", fa.\"user_id\", fa.\"workspace_id\", fa.\"draft_issue_id\", \
     fa.\"project_id\", fa.\"issue_id\", fa.\"comment_id\", fa.\"page_id\", \
     fa.\"entity_type\", fa.\"entity_identifier\", fa.\"is_deleted\", \
     fa.\"is_archived\", fa.\"external_id\", fa.\"external_source\", fa.\"size\", \
     fa.\"is_uploaded\", fa.\"storage_metadata\" \
     FROM file_assets fa \
     INNER JOIN workspaces w ON (fa.\"workspace_id\" = w.\"id\") \
     WHERE fa.\"deleted_at\" IS NULL AND fa.\"id\" = $1 AND w.\"slug\" = $2 \
     LIMIT 1",
    [
        ("created_at", Timestamptz),
        ("updated_at", Timestamptz),
        ("created_by_id", Uuid),
        ("updated_by_id", Uuid),
        ("deleted_at", Timestamptz),
        ("id", Uuid),
        ("attributes", Jsonb),
        ("asset", Varchar),
        ("user_id", Uuid),
        ("workspace_id", Uuid),
        ("draft_issue_id", Uuid),
        ("project_id", Uuid),
        ("issue_id", Uuid),
        ("comment_id", Uuid),
        ("page_id", Uuid),
        ("entity_type", Varchar),
        ("entity_identifier", Varchar),
        ("is_deleted", Bool),
        ("is_archived", Bool),
        ("external_id", Varchar),
        ("external_source", Varchar),
        ("size", Float8),
        ("is_uploaded", Bool),
        ("storage_metadata", Jsonb),
    ]
}

plane_query! {
    /// `FileAsset.objects.get(workspace__slug=slug, project_id=project_id, pk=pk)`
    /// (`plane/app/views/asset/v2.py:723`).
    ///
    /// Bind order: `$1` workspace slug, `$2` project id, `$3` asset id.
    FILE_ASSET_IN_PROJECT = "assets_file_asset_in_project",
    "SELECT fa.\"created_at\", fa.\"updated_at\", fa.\"created_by_id\", \
     fa.\"updated_by_id\", fa.\"deleted_at\", fa.\"id\", fa.\"attributes\", \
     fa.\"asset\", fa.\"user_id\", fa.\"workspace_id\", fa.\"draft_issue_id\", \
     fa.\"project_id\", fa.\"issue_id\", fa.\"comment_id\", fa.\"page_id\", \
     fa.\"entity_type\", fa.\"entity_identifier\", fa.\"is_deleted\", \
     fa.\"is_archived\", fa.\"external_id\", fa.\"external_source\", fa.\"size\", \
     fa.\"is_uploaded\", fa.\"storage_metadata\" \
     FROM file_assets fa \
     INNER JOIN workspaces w ON (fa.\"workspace_id\" = w.\"id\") \
     WHERE fa.\"deleted_at\" IS NULL AND fa.\"project_id\" = $2 \
       AND fa.\"id\" = $3 AND w.\"slug\" = $1 \
     LIMIT 1",
    [
        ("created_at", Timestamptz),
        ("updated_at", Timestamptz),
        ("created_by_id", Uuid),
        ("updated_by_id", Uuid),
        ("deleted_at", Timestamptz),
        ("id", Uuid),
        ("attributes", Jsonb),
        ("asset", Varchar),
        ("user_id", Uuid),
        ("workspace_id", Uuid),
        ("draft_issue_id", Uuid),
        ("project_id", Uuid),
        ("issue_id", Uuid),
        ("comment_id", Uuid),
        ("page_id", Uuid),
        ("entity_type", Varchar),
        ("entity_identifier", Varchar),
        ("is_deleted", Bool),
        ("is_archived", Bool),
        ("external_id", Varchar),
        ("external_source", Varchar),
        ("size", Float8),
        ("is_uploaded", Bool),
        ("storage_metadata", Jsonb),
    ]
}

plane_query! {
    /// `FileAsset.all_objects.filter(id=asset_id, workspace__slug=slug,
    /// deleted_at__isnull=True).first()` (`plane/app/views/asset/v2.py:834`).
    ///
    /// `all_objects` is Django's plain manager, so the statement carries the
    /// explicit `deleted_at IS NULL` the view wrote instead of a manager
    /// predicate.
    ///
    /// Bind order: `$1` asset id, `$2` workspace slug.
    FILE_ASSET_EXISTS_IN_WORKSPACE = "assets_file_asset_exists_in_workspace",
    "SELECT fa.\"created_at\", fa.\"updated_at\", fa.\"created_by_id\", \
     fa.\"updated_by_id\", fa.\"deleted_at\", fa.\"id\", fa.\"attributes\", \
     fa.\"asset\", fa.\"user_id\", fa.\"workspace_id\", fa.\"draft_issue_id\", \
     fa.\"project_id\", fa.\"issue_id\", fa.\"comment_id\", fa.\"page_id\", \
     fa.\"entity_type\", fa.\"entity_identifier\", fa.\"is_deleted\", \
     fa.\"is_archived\", fa.\"external_id\", fa.\"external_source\", fa.\"size\", \
     fa.\"is_uploaded\", fa.\"storage_metadata\" \
     FROM file_assets fa \
     INNER JOIN workspaces w ON (fa.\"workspace_id\" = w.\"id\") \
     WHERE fa.\"id\" = $1 AND w.\"slug\" = $2 AND fa.\"deleted_at\" IS NULL \
     ORDER BY fa.\"created_at\" DESC \
     LIMIT 1",
    [
        ("created_at", Timestamptz),
        ("updated_at", Timestamptz),
        ("created_by_id", Uuid),
        ("updated_by_id", Uuid),
        ("deleted_at", Timestamptz),
        ("id", Uuid),
        ("attributes", Jsonb),
        ("asset", Varchar),
        ("user_id", Uuid),
        ("workspace_id", Uuid),
        ("draft_issue_id", Uuid),
        ("project_id", Uuid),
        ("issue_id", Uuid),
        ("comment_id", Uuid),
        ("page_id", Uuid),
        ("entity_type", Varchar),
        ("entity_identifier", Varchar),
        ("is_deleted", Bool),
        ("is_archived", Bool),
        ("external_id", Varchar),
        ("external_source", Varchar),
        ("size", Float8),
        ("is_uploaded", Bool),
        ("storage_metadata", Jsonb),
    ]
}

plane_query! {
    /// `FileAsset.objects.get(id=asset_id, workspace__slug=slug,
    /// is_uploaded=True)` (`plane/app/views/asset/v2.py:965`).
    ///
    /// Bind order: `$1` asset id, `$2` workspace slug.
    FILE_ASSET_UPLOADED_IN_WORKSPACE = "assets_file_asset_uploaded_in_workspace",
    "SELECT fa.\"created_at\", fa.\"updated_at\", fa.\"created_by_id\", \
     fa.\"updated_by_id\", fa.\"deleted_at\", fa.\"id\", fa.\"attributes\", \
     fa.\"asset\", fa.\"user_id\", fa.\"workspace_id\", fa.\"draft_issue_id\", \
     fa.\"project_id\", fa.\"issue_id\", fa.\"comment_id\", fa.\"page_id\", \
     fa.\"entity_type\", fa.\"entity_identifier\", fa.\"is_deleted\", \
     fa.\"is_archived\", fa.\"external_id\", fa.\"external_source\", fa.\"size\", \
     fa.\"is_uploaded\", fa.\"storage_metadata\" \
     FROM file_assets fa \
     INNER JOIN workspaces w ON (fa.\"workspace_id\" = w.\"id\") \
     WHERE fa.\"deleted_at\" IS NULL AND fa.\"id\" = $1 AND w.\"slug\" = $2 \
       AND fa.\"is_uploaded\" \
     LIMIT 1",
    [
        ("created_at", Timestamptz),
        ("updated_at", Timestamptz),
        ("created_by_id", Uuid),
        ("updated_by_id", Uuid),
        ("deleted_at", Timestamptz),
        ("id", Uuid),
        ("attributes", Jsonb),
        ("asset", Varchar),
        ("user_id", Uuid),
        ("workspace_id", Uuid),
        ("draft_issue_id", Uuid),
        ("project_id", Uuid),
        ("issue_id", Uuid),
        ("comment_id", Uuid),
        ("page_id", Uuid),
        ("entity_type", Varchar),
        ("entity_identifier", Varchar),
        ("is_deleted", Bool),
        ("is_archived", Bool),
        ("external_id", Varchar),
        ("external_source", Varchar),
        ("size", Float8),
        ("is_uploaded", Bool),
        ("storage_metadata", Jsonb),
    ]
}

plane_query! {
    /// `FileAsset.objects.get(id=asset_id, workspace__slug=slug,
    /// project_id=project_id, is_uploaded=True)`
    /// (`plane/app/views/asset/v2.py:999`).
    ///
    /// Bind order: `$1` asset id, `$2` workspace slug, `$3` project id.
    FILE_ASSET_UPLOADED_IN_PROJECT = "assets_file_asset_uploaded_in_project",
    "SELECT fa.\"created_at\", fa.\"updated_at\", fa.\"created_by_id\", \
     fa.\"updated_by_id\", fa.\"deleted_at\", fa.\"id\", fa.\"attributes\", \
     fa.\"asset\", fa.\"user_id\", fa.\"workspace_id\", fa.\"draft_issue_id\", \
     fa.\"project_id\", fa.\"issue_id\", fa.\"comment_id\", fa.\"page_id\", \
     fa.\"entity_type\", fa.\"entity_identifier\", fa.\"is_deleted\", \
     fa.\"is_archived\", fa.\"external_id\", fa.\"external_source\", fa.\"size\", \
     fa.\"is_uploaded\", fa.\"storage_metadata\" \
     FROM file_assets fa \
     INNER JOIN workspaces w ON (fa.\"workspace_id\" = w.\"id\") \
     WHERE fa.\"deleted_at\" IS NULL AND fa.\"id\" = $1 AND w.\"slug\" = $2 \
       AND fa.\"project_id\" = $3 AND fa.\"is_uploaded\" \
     LIMIT 1",
    [
        ("created_at", Timestamptz),
        ("updated_at", Timestamptz),
        ("created_by_id", Uuid),
        ("updated_by_id", Uuid),
        ("deleted_at", Timestamptz),
        ("id", Uuid),
        ("attributes", Jsonb),
        ("asset", Varchar),
        ("user_id", Uuid),
        ("workspace_id", Uuid),
        ("draft_issue_id", Uuid),
        ("project_id", Uuid),
        ("issue_id", Uuid),
        ("comment_id", Uuid),
        ("page_id", Uuid),
        ("entity_type", Varchar),
        ("entity_identifier", Varchar),
        ("is_deleted", Bool),
        ("is_archived", Bool),
        ("external_id", Varchar),
        ("external_source", Varchar),
        ("size", Float8),
        ("is_uploaded", Bool),
        ("storage_metadata", Jsonb),
    ]
}

plane_query! {
    /// `FileAsset.objects.filter(issue_id=issue_id,
    /// entity_type=ISSUE_ATTACHMENT, workspace__slug=slug,
    /// project_id=project_id, is_uploaded=True)`
    /// (`plane/app/views/issue/attachment.py:232-238`).
    ///
    /// The extra `w."slug"` column is what `IssueAttachmentSerializer`'s
    /// `asset_url` property reads as `self.workspace.slug`
    /// (`plane/db/models/asset.py:94`); Django pays one query per row for it.
    ///
    /// Bind order: `$1` issue id, `$2` workspace slug, `$3` project id.
    ISSUE_ATTACHMENTS_BY_ISSUE = "assets_issue_attachments_by_issue",
    "SELECT fa.\"created_at\", fa.\"updated_at\", fa.\"created_by_id\", \
     fa.\"updated_by_id\", fa.\"deleted_at\", fa.\"id\", fa.\"attributes\", \
     fa.\"asset\", fa.\"user_id\", fa.\"workspace_id\", fa.\"draft_issue_id\", \
     fa.\"project_id\", fa.\"issue_id\", fa.\"comment_id\", fa.\"page_id\", \
     fa.\"entity_type\", fa.\"entity_identifier\", fa.\"is_deleted\", \
     fa.\"is_archived\", fa.\"external_id\", fa.\"external_source\", fa.\"size\", \
     fa.\"is_uploaded\", fa.\"storage_metadata\", w.\"slug\" \
     FROM file_assets fa \
     INNER JOIN workspaces w ON (fa.\"workspace_id\" = w.\"id\") \
     WHERE fa.\"deleted_at\" IS NULL AND fa.\"issue_id\" = $1 \
       AND fa.\"entity_type\" = 'ISSUE_ATTACHMENT' AND w.\"slug\" = $2 \
       AND fa.\"project_id\" = $3 AND fa.\"is_uploaded\" \
     ORDER BY fa.\"created_at\" DESC",
    [
        ("created_at", Timestamptz),
        ("updated_at", Timestamptz),
        ("created_by_id", Uuid),
        ("updated_by_id", Uuid),
        ("deleted_at", Timestamptz),
        ("id", Uuid),
        ("attributes", Jsonb),
        ("asset", Varchar),
        ("user_id", Uuid),
        ("workspace_id", Uuid),
        ("draft_issue_id", Uuid),
        ("project_id", Uuid),
        ("issue_id", Uuid),
        ("comment_id", Uuid),
        ("page_id", Uuid),
        ("entity_type", Varchar),
        ("entity_identifier", Varchar),
        ("is_deleted", Bool),
        ("is_archived", Bool),
        ("external_id", Varchar),
        ("external_source", Varchar),
        ("size", Float8),
        ("is_uploaded", Bool),
        ("storage_metadata", Jsonb),
        ("slug", Varchar),
    ]
}

plane_query! {
    /// `FileAsset.objects.get(id=pk, workspace__slug=slug,
    /// project_id=project_id, issue_id=issue_id)`
    /// (`plane/app/views/issue/attachment.py:214`).
    ///
    /// The extra `w."slug"` column feeds `asset_url`, as in
    /// [`ISSUE_ATTACHMENTS_BY_ISSUE`].
    ///
    /// Bind order: `$1` asset id, `$2` workspace slug, `$3` project id,
    /// `$4` issue id.
    ISSUE_ATTACHMENT_BY_ID = "assets_issue_attachment_by_id",
    "SELECT fa.\"created_at\", fa.\"updated_at\", fa.\"created_by_id\", \
     fa.\"updated_by_id\", fa.\"deleted_at\", fa.\"id\", fa.\"attributes\", \
     fa.\"asset\", fa.\"user_id\", fa.\"workspace_id\", fa.\"draft_issue_id\", \
     fa.\"project_id\", fa.\"issue_id\", fa.\"comment_id\", fa.\"page_id\", \
     fa.\"entity_type\", fa.\"entity_identifier\", fa.\"is_deleted\", \
     fa.\"is_archived\", fa.\"external_id\", fa.\"external_source\", fa.\"size\", \
     fa.\"is_uploaded\", fa.\"storage_metadata\", w.\"slug\" \
     FROM file_assets fa \
     INNER JOIN workspaces w ON (fa.\"workspace_id\" = w.\"id\") \
     WHERE fa.\"deleted_at\" IS NULL AND fa.\"id\" = $1 AND w.\"slug\" = $2 \
       AND fa.\"project_id\" = $3 AND fa.\"issue_id\" = $4 \
     LIMIT 1",
    [
        ("created_at", Timestamptz),
        ("updated_at", Timestamptz),
        ("created_by_id", Uuid),
        ("updated_by_id", Uuid),
        ("deleted_at", Timestamptz),
        ("id", Uuid),
        ("attributes", Jsonb),
        ("asset", Varchar),
        ("user_id", Uuid),
        ("workspace_id", Uuid),
        ("draft_issue_id", Uuid),
        ("project_id", Uuid),
        ("issue_id", Uuid),
        ("comment_id", Uuid),
        ("page_id", Uuid),
        ("entity_type", Varchar),
        ("entity_identifier", Varchar),
        ("is_deleted", Bool),
        ("is_archived", Bool),
        ("external_id", Varchar),
        ("external_source", Varchar),
        ("size", Float8),
        ("is_uploaded", Bool),
        ("storage_metadata", Jsonb),
        ("slug", Varchar),
    ]
}

plane_query! {
    /// The membership half of `FileAsset.is_project_accessible_to`
    /// (`plane/db/models/asset.py:124-133`):
    /// `ProjectMember.objects.filter(member=user, workspace_id=…,
    /// project_id=…, is_active=True).values("role",
    /// "project__guest_view_all_features").first()`.
    ///
    /// One statement for the whole asset list instead of one per asset: the
    /// Python calls `.first()` inside a list comprehension, so it runs N+1
    /// queries; `ORDER BY created_at DESC` keeps the same "newest row wins"
    /// tie-break for a duplicated membership.
    ///
    /// Bind order: `$1` member id, `$2` project ids, `$3` workspace ids.
    PROJECT_MEMBERSHIPS_FOR_USER = "assets_project_memberships_for_user",
    "SELECT pm.\"project_id\", pm.\"workspace_id\", pm.\"role\", \
     p.\"guest_view_all_features\" \
     FROM project_members pm \
     INNER JOIN projects p ON (pm.\"project_id\" = p.\"id\") \
     WHERE pm.\"deleted_at\" IS NULL AND pm.\"member_id\" = $1 \
       AND pm.\"is_active\" AND pm.\"project_id\" = ANY($2) \
       AND pm.\"workspace_id\" = ANY($3) \
     ORDER BY pm.\"created_at\" DESC",
    [
        ("project_id", Uuid),
        ("workspace_id", Uuid),
        ("role", Int2),
        ("guest_view_all_features", Bool),
    ]
}

plane_query! {
    /// `plane/app/permissions/base.py:124-131`: whether the caller is a
    /// *restricted* project guest (`role=GUEST`, `is_active`, project's
    /// `guest_view_all_features=False`).
    ///
    /// Bind order: `$1` workspace slug, `$2` project id, `$3` member id.
    PROJECT_IS_RESTRICTED_GUEST = "assets_project_is_restricted_guest",
    "SELECT EXISTS ( \
       SELECT 1 FROM project_members pm \
       INNER JOIN projects p ON (pm.\"project_id\" = p.\"id\") \
       INNER JOIN workspaces w ON (pm.\"workspace_id\" = w.\"id\") \
       WHERE pm.\"deleted_at\" IS NULL AND pm.\"role\" = 5 AND pm.\"is_active\" \
         AND w.\"slug\" = $1 AND pm.\"project_id\" = $2 \
         AND pm.\"member_id\" = $3 AND p.\"guest_view_all_features\" = FALSE \
     )",
    [("exists", Bool)]
}

plane_query! {
    /// `plane/app/permissions/base.py:135-140`: whether the guest created the
    /// issue. `Issue.objects` is the soft-deletion manager, so a deleted issue
    /// does not count.
    ///
    /// Bind order: `$1` issue id, `$2` workspace slug, `$3` project id,
    /// `$4` member id.
    ISSUE_OWNED_BY_USER_IN_WORKSPACE = "assets_issue_owned_by_user_in_workspace",
    "SELECT EXISTS ( \
       SELECT 1 FROM issues i \
       INNER JOIN workspaces w ON (i.\"workspace_id\" = w.\"id\") \
       WHERE i.\"deleted_at\" IS NULL AND i.\"id\" = $1 AND w.\"slug\" = $2 \
         AND i.\"project_id\" = $3 AND i.\"created_by_id\" = $4 \
     )",
    [("exists", Bool)]
}

plane_query! {
    /// `plane/db/models/asset.py:148`: the last branch of
    /// `is_project_accessible_to`
    /// (`Issue.objects.filter(pk=…, project_id=…, created_by=…)`), batched for
    /// a whole asset list — the Python runs it per restricted-guest asset.
    ///
    /// Bind order: `$1` issue ids, `$2` member id.
    ISSUES_OWNED_BY_USER = "assets_issues_owned_by_user",
    "SELECT i.\"id\", i.\"project_id\" \
     FROM issues i \
     WHERE i.\"deleted_at\" IS NULL AND i.\"id\" = ANY($1) \
       AND i.\"created_by_id\" = $2",
    [("id", Uuid), ("project_id", Uuid)]
}

plane_query! {
    /// `plane/db/models/asset.py:139` — `self.comment.issue_id` for an asset
    /// bound to a comment, which the ORM loads with one query per asset.
    ///
    /// Bind order: `$1` comment ids.
    COMMENT_ISSUE_IDS = "assets_comment_issue_ids",
    "SELECT c.\"id\", c.\"issue_id\" \
     FROM issue_comments c \
     WHERE c.\"deleted_at\" IS NULL AND c.\"id\" = ANY($1)",
    [("id", Uuid), ("issue_id", Uuid)]
}

plane_query! {
    /// The project half of `can_modify_asset` (`plane/app/views/asset/v2.py:50-56`):
    /// `ProjectMember.objects.filter(member=user, workspace_id=asset.workspace_id,
    /// project_id=asset.project_id, is_active=True).values_list("role",
    /// flat=True).first()`.
    ///
    /// The `PROJECT_MEMBER_ROLE` variant in `plane-permissions` joins on the
    /// workspace **slug**; this one takes the asset's `workspace_id` because
    /// `can_modify_asset` already has the row and no slug.
    ///
    /// `ProjectMember.Meta.ordering` is `("-created_at",)`
    /// (`plane/db/models/project.py:305`), and `.first()` applies it, so the
    /// statement ends with `ORDER BY pm."created_at" DESC LIMIT 1`.
    ///
    /// Bind order: `$1` member id, `$2` project id, `$3` workspace id.
    PROJECT_MEMBER_ROLE_BY_IDS = "assets_project_member_role_by_ids",
    "SELECT pm.\"role\" \
     FROM project_members pm \
     WHERE pm.\"deleted_at\" IS NULL AND pm.\"is_active\" \
       AND pm.\"member_id\" = $1 AND pm.\"project_id\" = ANY($2) \
       AND pm.\"workspace_id\" = $3",
    [("role", Int2)]
}

plane_query! {
    /// `Issue.all_objects.filter(pk=asset.issue_id).values_list("project_id",
    /// flat=True)` for `get_owning_project_ids` (`v2.py:47-53`). `all_objects`
    /// has no soft-deletion predicate.
    ///
    /// Bind order: `$1` issue id.
    ISSUE_ANY_STATE_PROJECT_ID_BY_PK = "assets_issue_any_state_project_id_by_pk",
    "SELECT i.\"project_id\" FROM issues i WHERE i.\"id\" = $1 LIMIT 1",
    [("project_id", Uuid)]
}

plane_query! {
    /// `IssueComment.all_objects.filter(pk=asset.comment_id).values_list(
    /// "project_id", flat=True)` (`v2.py:50`).
    ///
    /// Bind order: `$1` comment id.
    COMMENT_ANY_STATE_PROJECT_ID_BY_PK =
        "assets_comment_any_state_project_id_by_pk",
    "SELECT c.\"project_id\" FROM issue_comments c WHERE c.\"id\" = $1 LIMIT 1",
    [("project_id", Uuid)]
}

plane_query! {
    /// `ProjectPage.all_objects.filter(page_id=asset.page_id).values_list(
    /// "project_id", flat=True)` (`v2.py:52`): every link, soft-deleted ones
    /// included.
    ///
    /// Bind order: `$1` page id.
    PROJECT_PAGE_ANY_STATE_PROJECT_IDS_BY_PAGE =
        "assets_project_page_any_state_project_ids_by_page",
    "SELECT pp.\"project_id\" FROM project_pages pp WHERE pp.\"page_id\" = $1",
    [("project_id", Uuid)]
}

plane_query! {
    /// `Issue.objects.filter(pk=…).values_list("project_id", flat=True)
    /// .first()` (`v2.py:154-155`, `get_entity_project_id`). The soft-deletion
    /// manager filters `issues.deleted_at IS NULL`.
    ///
    /// Bind order: `$1` issue id.
    ISSUE_OWNING_PROJECT_ID = "assets_issue_owning_project_id",
    "SELECT i.\"project_id\" FROM issues i \
     WHERE i.\"deleted_at\" IS NULL AND i.\"id\" = $1 LIMIT 1",
    [("project_id", Uuid)]
}

plane_query! {
    /// `IssueComment.objects.filter(pk=…).values_list("project_id",
    /// flat=True).first()` (`v2.py:156-157`).
    ///
    /// Bind order: `$1` comment id.
    COMMENT_OWNING_PROJECT_ID = "assets_comment_owning_project_id",
    "SELECT c.\"project_id\" FROM issue_comments c \
     WHERE c.\"deleted_at\" IS NULL AND c.\"id\" = $1 LIMIT 1",
    [("project_id", Uuid)]
}

plane_query! {
    /// `ProjectPage.objects.filter(page_id=…,
    /// project__project_projectmember__member=user,
    /// project__project_projectmember__is_active=True).values_list(
    /// "project_id", flat=True).first()` (`v2.py:158-167`).
    ///
    /// The manager adds `project_pages.deleted_at IS NULL`; the relation joins
    /// do not add `project_members.deleted_at` (`PROJECT_MEMBER_*` elsewhere is
    /// explicit on its own manager). `ProjectPage.Meta.ordering =
    /// ("-created_at",)` is what `.first()` applies.
    ///
    /// Bind order: `$1` page id, `$2` member id.
    PAGE_OWNING_PROJECT_ID = "assets_page_owning_project_id",
    "SELECT pp.\"project_id\" FROM project_pages pp \
     INNER JOIN projects p ON p.\"id\" = pp.\"project_id\" \
     INNER JOIN project_members pm ON pm.\"project_id\" = p.\"id\" \
     WHERE pp.\"deleted_at\" IS NULL AND pp.\"page_id\" = $1 \
       AND pm.\"member_id\" = $2 AND pm.\"is_active\" \
     ORDER BY pp.\"created_at\" DESC LIMIT 1",
    [("project_id", Uuid)]
}

plane_query! {
    /// The owner join of `FileAsset.is_project_accessible_to`
    /// (`plane/db/models/asset.py:134-150`), batched for a list of asset rows:
    /// `issue__project_id`, `issue__created_by_id` through the asset's
    /// `issue_id`. The join is a plain `issues` join (no `deleted_at` manager).
    ///
    /// Bind order: `$1` issue ids.
    ISSUE_OWNERS_FOR_ASSETS = "assets_issue_owners_for_assets",
    "SELECT i.\"id\", i.\"project_id\", i.\"created_by_id\" FROM issues i \
     WHERE i.\"id\" = ANY($1::uuid[])",
    [("id", Uuid), ("project_id", Uuid), ("created_by_id", Uuid)]
}

plane_query! {
    /// The comment half of the owner joins: `comment__project_id`,
    /// `comment__issue__created_by_id`. `issue_comments` joins its issue with
    /// a LEFT JOIN because the comment's issue FK is nullable in principle and
    /// Django renders the relation as LEFT OUTER JOIN.
    ///
    /// Bind order: `$1` comment ids.
    COMMENT_OWNERS_FOR_ASSETS = "assets_comment_owners_for_assets",
    "SELECT c.\"id\", c.\"project_id\", ci.\"created_by_id\" \
     FROM issue_comments c \
     LEFT JOIN issues ci ON ci.\"id\" = c.\"issue_id\" \
     WHERE c.\"id\" = ANY($1::uuid[])",
    [
        ("id", Uuid),
        ("project_id", Uuid),
        ("created_by_id", Uuid),
    ]
}

plane_query! {
    /// The page half of the owner joins: the correlated subquery
    /// `ProjectPage.objects.filter(page_id=OuterRef("page_id")).values(
    /// "project_id")[:1]` (`asset.py:137-139`), batched. `ProjectPage.objects`
    /// filters `deleted_at IS NULL` and `Meta.ordering = ("-created_at",)`
    /// makes `.first()` the newest link per page.
    ///
    /// Bind order: `$1` page ids.
    PAGE_PROJECTS_FOR_ASSETS = "assets_page_projects_for_assets",
    "SELECT pp.\"page_id\", pp.\"project_id\" FROM project_pages pp \
     WHERE pp.\"deleted_at\" IS NULL AND pp.\"page_id\" = ANY($1::uuid[]) \
     ORDER BY pp.\"created_at\" DESC",
    [("page_id", Uuid), ("project_id", Uuid)]
}

plane_query! {
    /// `DraftIssue.objects.filter(pk=…, workspace_id=…, created_by=user)
    /// .exists()` (`v2.py:115-116`). The soft-deletion manager filters
    /// `draft_issues.deleted_at IS NULL`.
    ///
    /// Bind order: `$1` draft issue id, `$2` workspace id, `$3` creator id.
    DRAFT_ISSUE_BINDABLE = "assets_draft_issue_bindable",
    "SELECT EXISTS (SELECT 1 FROM draft_issues d \
     WHERE d.\"deleted_at\" IS NULL AND d.\"id\" = $1 \
       AND d.\"workspace_id\" = $2 AND d.\"created_by_id\" = $3) AS \"exists\"",
    [("exists", Bool)]
}

plane_query! {
    /// `Issue.objects.filter(pk=…, workspace_id=…, project_id=…).exists()` in
    /// `can_bind_asset` (`v2.py:117-142`) when the caller passed a project id.
    ///
    /// Bind order: `$1` issue id, `$2` workspace id, `$3` project id.
    ISSUE_BINDABLE_IN_PROJECT = "assets_issue_bindable_in_project",
    "SELECT EXISTS (SELECT 1 FROM issues i \
     WHERE i.\"deleted_at\" IS NULL AND i.\"id\" = $1 \
       AND i.\"workspace_id\" = $2 AND i.\"project_id\" = $3) AS \"exists\"",
    [("exists", Bool)]
}

plane_query! {
    /// `Issue.objects.filter(pk=…, workspace_id=…, project__project_projectmember
    /// __member=user, project__project_projectmember__is_active=True).exists()`
    /// (`v2.py:125-132`) when no project id was supplied.
    ///
    /// Bind order: `$1` issue id, `$2` workspace id, `$3` member id.
    ISSUE_BINDABLE_FOR_MEMBER = "assets_issue_bindable_for_member",
    "SELECT EXISTS (SELECT 1 FROM issues i \
     INNER JOIN projects p ON p.\"id\" = i.\"project_id\" \
     INNER JOIN project_members pm ON pm.\"project_id\" = p.\"id\" \
     WHERE i.\"deleted_at\" IS NULL AND i.\"id\" = $1 \
       AND i.\"workspace_id\" = $2 AND pm.\"member_id\" = $3 \
       AND pm.\"is_active\") AS \"exists\"",
    [("exists", Bool)]
}

plane_query! {
    /// `IssueComment.objects.filter(pk=…, workspace_id=…,
    /// project_id=…).exists()` in `can_bind_asset`.
    ///
    /// Bind order: `$1` comment id, `$2` workspace id, `$3` project id.
    COMMENT_BINDABLE_IN_PROJECT = "assets_comment_bindable_in_project",
    "SELECT EXISTS (SELECT 1 FROM issue_comments c \
     WHERE c.\"deleted_at\" IS NULL AND c.\"id\" = $1 \
       AND c.\"workspace_id\" = $2 AND c.\"project_id\" = $3) AS \"exists\"",
    [("exists", Bool)]
}

plane_query! {
    /// `IssueComment.objects.filter(pk=…, workspace_id=…,
    /// project__project_projectmember__member=user,
    /// project__project_projectmember__is_active=True).exists()`.
    ///
    /// Bind order: `$1` comment id, `$2` workspace id, `$3` member id.
    COMMENT_BINDABLE_FOR_MEMBER = "assets_comment_bindable_for_member",
    "SELECT EXISTS (SELECT 1 FROM issue_comments c \
     INNER JOIN projects p ON p.\"id\" = c.\"project_id\" \
     INNER JOIN project_members pm ON pm.\"project_id\" = p.\"id\" \
     WHERE c.\"deleted_at\" IS NULL AND c.\"id\" = $1 \
       AND c.\"workspace_id\" = $2 AND pm.\"member_id\" = $3 \
       AND pm.\"is_active\") AS \"exists\"",
    [("exists", Bool)]
}

plane_query! {
    /// `Page.objects.filter(pk=…, workspace_id=…, project_pages__project_id=…,
    /// project_pages__deleted_at__isnull=True).exists()`.
    ///
    /// Bind order: `$1` page id, `$2` workspace id, `$3` project id.
    PAGE_BINDABLE_IN_PROJECT = "assets_page_bindable_in_project",
    "SELECT EXISTS (SELECT 1 FROM pages p \
     INNER JOIN project_pages pp ON pp.\"page_id\" = p.\"id\" \
     WHERE p.\"deleted_at\" IS NULL AND p.\"id\" = $1 \
       AND p.\"workspace_id\" = $2 AND pp.\"project_id\" = $3 \
       AND pp.\"deleted_at\" IS NULL) AS \"exists\"",
    [("exists", Bool)]
}

plane_query! {
    /// `Page.objects.filter(pk=…, workspace_id=…,
    /// project_pages__project__project_projectmember__member=user,
    /// project_pages__project__project_projectmember__is_active=True,
    /// project_pages__deleted_at__isnull=True).exists()`.
    ///
    /// Bind order: `$1` page id, `$2` workspace id, `$3` member id.
    PAGE_BINDABLE_FOR_MEMBER = "assets_page_bindable_for_member",
    "SELECT EXISTS (SELECT 1 FROM pages p \
     INNER JOIN project_pages pp ON pp.\"page_id\" = p.\"id\" \
     INNER JOIN projects pj ON pj.\"id\" = pp.\"project_id\" \
     INNER JOIN project_members pm ON pm.\"project_id\" = pj.\"id\" \
     WHERE p.\"deleted_at\" IS NULL AND p.\"id\" = $1 \
       AND p.\"workspace_id\" = $2 AND pp.\"deleted_at\" IS NULL \
       AND pm.\"member_id\" = $3 AND pm.\"is_active\") AS \"exists\"",
    [("exists", Bool)]
}

plane_query! {
    /// The restricted-guest half of `can_bind_asset` for an issue:
    /// `Issue.objects.filter(pk=…).values_list("id", "project_id").first()`.
    ///
    /// Bind order: `$1` issue id.
    ISSUE_BIND_TARGET = "assets_issue_bind_target",
    "SELECT i.\"id\", i.\"project_id\" FROM issues i \
     WHERE i.\"deleted_at\" IS NULL AND i.\"id\" = $1 LIMIT 1",
    [("id", Uuid), ("project_id", Uuid)]
}

plane_query! {
    /// The restricted-guest half of `can_bind_asset` for a comment:
    /// `IssueComment.objects.filter(pk=…).values_list("issue_id", "project_id")
    /// .first()`.
    ///
    /// Bind order: `$1` comment id.
    COMMENT_BIND_TARGET = "assets_comment_bind_target",
    "SELECT c.\"issue_id\", c.\"project_id\" FROM issue_comments c \
     WHERE c.\"deleted_at\" IS NULL AND c.\"id\" = $1 LIMIT 1",
    [("issue_id", Uuid), ("project_id", Uuid)]
}

/// Every catalogued statement of this group, in declaration order.
pub static ALL_QUERIES: &[&Query] = &[
    &FILE_ASSETS_BY_ASSET,
    &USER_FILE_ASSETS_BY_ASSET,
    &FILE_ASSET_BY_ID,
    &FILE_ASSET_BY_ID_IN_WORKSPACE,
    &FILE_ASSET_IN_PROJECT,
    &FILE_ASSET_EXISTS_IN_WORKSPACE,
    &FILE_ASSET_UPLOADED_IN_WORKSPACE,
    &FILE_ASSET_UPLOADED_IN_PROJECT,
    &ISSUE_ATTACHMENTS_BY_ISSUE,
    &ISSUE_ATTACHMENT_BY_ID,
    &PROJECT_MEMBERSHIPS_FOR_USER,
    &PROJECT_IS_RESTRICTED_GUEST,
    &ISSUE_OWNED_BY_USER_IN_WORKSPACE,
    &ISSUES_OWNED_BY_USER,
    &COMMENT_ISSUE_IDS,
    &PROJECT_MEMBER_ROLE_BY_IDS,
    &ISSUE_ANY_STATE_PROJECT_ID_BY_PK,
    &COMMENT_ANY_STATE_PROJECT_ID_BY_PK,
    &PROJECT_PAGE_ANY_STATE_PROJECT_IDS_BY_PAGE,
    &ISSUE_OWNING_PROJECT_ID,
    &COMMENT_OWNING_PROJECT_ID,
    &PAGE_OWNING_PROJECT_ID,
    &ISSUE_OWNERS_FOR_ASSETS,
    &COMMENT_OWNERS_FOR_ASSETS,
    &PAGE_PROJECTS_FOR_ASSETS,
    &DRAFT_ISSUE_BINDABLE,
    &ISSUE_BINDABLE_IN_PROJECT,
    &ISSUE_BINDABLE_FOR_MEMBER,
    &COMMENT_BINDABLE_IN_PROJECT,
    &COMMENT_BINDABLE_FOR_MEMBER,
    &PAGE_BINDABLE_IN_PROJECT,
    &PAGE_BINDABLE_FOR_MEMBER,
    &ISSUE_BIND_TARGET,
    &COMMENT_BIND_TARGET,
];
